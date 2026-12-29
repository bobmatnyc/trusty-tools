#!/usr/bin/env bash
#
# check_require_full_selftest.sh — self-test for lib/require_full.sh and for
# the gates that owe it (#14249).
#
# Why: in a worktree that sparse checkout left incomplete, a gate that reads the
#   files on disk covers less and can still pass. A new gate can forget the rule.
# What: makes a small repository with a real sparse worktree and a stub `cargo`
#   that records every call, then shows that
#     1. the rule passes a full worktree and a directory outside git, and
#        refuses a sparse worktree and a checkout git cannot read;
#     2. the line cap finds an oversized file in the full worktree and refuses
#        in the sparse one, where that file is absent;
#     3. the test selection refuses before any cargo call;
#     4. the ADR check refuses where docs/adr is present and another decisions
#        directory is not, and its skill copy runs as before without the rule;
#     5. every scripts/check* gate, and each script in ALSO, refuses there
#        before any cargo call, unless EXEMPT names it with a reason;
#     6. the two release scripts that write files have written none.
# Usage: bash scripts/check_require_full_selftest.sh
# Exit: 0 when every case holds; 1 naming each case that does not.
# Test: this file is the test; line-cap.yml runs it on every PR.

set -uo pipefail

# <file>|<reason>. Only a check that reads no working-tree file belongs here.
EXEMPT='
check_bundle_pr_current.sh|reads commits only, never the working tree
check_changelog_fragment.sh|judges the commits or the index; an absent manifest or changelog makes it fail
check_fastembed_cache.sh|reads a model cache directory given by path
check_issue_labels.py|reads JSON files given by path
check_ort_runtime_load.sh|runs one binary given by path
check_owner_scenarios.py|reads the files given by path and fails on an absent one
check_test_count.sh|runs the command it is given, or reads a given file, and counts tests in the output; it reads no file of the repository itself
'
# Scripts with another name that answer for the repository.
ALSO='bump-version.sh ci-crate-relevance.sh member-gate-lints.sh package_content.sh
preflight-publish.sh publish-dry-run-order.sh release-gate.sh select-test-crates.sh test_trusty_common_lanes.sh'

# args_of <file>: the arguments a gate needs to get past its usage check.
args_of() {
  case "$1" in
    bump-version.sh) echo "alpha patch --no-changelog" ;;
    package_content.sh) echo "--version 1.2.3" ;;
    check-changelog-assembled.sh | check-crate-size.sh | check-tag-publish-parity.sh) echo "alpha 1.0.0" ;;
    check-tag-ancestry.sh) echo "HEAD" ;;
    check_asset_test_filter.py) echo "check" ;;
    check_content.py) echo "public-leaks" ;;
    select-test-crates.sh) echo "--files crates/alpha/src/lib.rs" ;;
  esac
}

SCRIPTS="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
WORK="$(mktemp -d "${TMPDIR:-/tmp}/require-full.XXXXXX")" || exit 1
WORK="$(cd "$WORK" && pwd -P)"
trap 'rm -rf "$WORK"' EXIT
FAILED=0
PASSED=0
ok() { PASSED=$((PASSED + 1)); echo "ok   - $1"; }
bad() {
  FAILED=$((FAILED + 1))
  echo "FAIL - $1"
  [ -z "${2:-}" ] || printf '%s\n' "$2" | head -8 | sed 's/^/       /'
}
setup() { "$@" >/dev/null 2>&1 || { echo "FAIL - setup: $*" >&2; exit 1; }; }

# run <dir> <command>...: sets OUT and RC, with the stub cargo first on PATH.
CARGO_LOG="$WORK/cargo.log"
run() {
  local dir="$1"
  shift
  : >"$CARGO_LOG"
  RC=0
  OUT="$(cd "$dir" && PATH="$WORK/bin:$PATH" CARGO_LOG="$CARGO_LOG" "$@" 2>&1 </dev/null)" || RC=$?
}
# refused <name>: the last run refused, named the repair, and called no cargo.
refused() {
  if [ "$RC" -ne 0 ] && [[ "$OUT" == *"git sparse-checkout disable"* ]] && [ ! -s "$CARGO_LOG" ]; then
    ok "$1 (exit $RC)"
  else
    bad "$1: exit $RC, cargo calls: $(grep -c . "$CARGO_LOG")" "$OUT"
  fi
}
# expect <name> <exit> [<text>]
expect() {
  if [ "$RC" -eq "$2" ] && [[ "$OUT" == *"${3:-}"* ]]; then ok "$1 (exit $RC)"; else bad "$1: exit $RC, want $2" "$OUT"; fi
}

# ---- the repository: 510 small files, over the line cap's scan floor, and one
# oversized file in the crate that the sparse worktree leaves out.
FULL="$WORK/full"
SPARSE="$WORK/sparse"
mkdir -p "$WORK/bin" "$FULL/crates/alpha/src" "$FULL/crates/beta/src"
printf '#!/bin/sh\necho "$*" >>"$CARGO_LOG"\nexit 1\n' >"$WORK/bin/cargo"
chmod 755 "$WORK/bin/cargo"
cp -R "$SCRIPTS" "$FULL/scripts"
printf '[workspace]\nmembers = ["crates/*"]\n' >"$FULL/Cargo.toml"
for c in alpha beta; do
  printf '[package]\nname = "%s"\nversion = "1.0.0"\n' "$c" >"$FULL/crates/$c/Cargo.toml"
done
for ((i = 0; i < 510; i++)); do echo "pub fn f() {}" >"$FULL/crates/alpha/src/f$i.rs"; done
setup git -C "$FULL" init -q
setup git -C "$FULL" add -A
# The line cap of the fixture accepts the scripts' own size, so only big.rs can break it.
setup bash "$FULL/scripts/check_line_cap.sh" --seed
for ((i = 0; i < 600; i++)); do echo "pub fn f$i() {}"; done >"$FULL/crates/beta/src/big.rs"
# One sound ADR, and a violation in the decisions directory that is left out.
mkdir -p "$FULL/docs/adr" "$FULL/docs/beta/decisions"
printf '# 0001. Seed\n\n- **Status:** Rejected\n\n## Context\n\nx\n\n## Decision\n\nx\n\n## Consequences\n\nx\n' \
  >"$FULL/docs/adr/0001-seed.md"
echo "# 0002. Not listed in a README" >"$FULL/docs/beta/decisions/0002-seed.md"
setup git -C "$FULL" add -A
setup git -C "$FULL" -c user.name=t -c user.email=t -c commit.gpgsign=false commit -q -m base
setup git -C "$FULL" worktree add --detach --no-checkout "$SPARSE"
setup git -C "$SPARSE" sparse-checkout set --cone scripts crates/alpha docs/adr
setup git -C "$SPARSE" checkout
[ -d "$SPARSE/crates/alpha" ] && [ ! -e "$SPARSE/crates/beta" ] || { echo "FAIL - setup: the worktree is not sparse" >&2; exit 1; }

# ---- 1. the rule
RULE="$SCRIPTS/lib/require_full.sh"
run "$FULL" bash "$RULE" "$FULL"
expect "rule: full worktree passes" 0
[ -z "$OUT" ] || bad "rule: a full worktree gets no output" "$OUT"
run "$SPARSE" bash "$RULE" "$SPARSE"
refused "rule: sparse worktree is refused"
run "$WORK" bash "$RULE" "$SPARSE/scripts/lib"
refused "rule: a directory inside a sparse worktree is refused"
mkdir "$WORK/plain"
run "$WORK/plain" bash "$RULE" "$WORK/plain"
expect "rule: a directory outside git passes" 0
run "$WORK" bash "$RULE" "$WORK/absent"
expect "rule: an absent directory is refused" 2 "not a directory"
setup git -C "$FULL" update-index --skip-worktree Cargo.toml
run "$FULL" bash "$RULE" "$FULL"
expect "rule: a marked file that is present passes" 0
setup git -C "$FULL" update-index --no-skip-worktree Cargo.toml
mkdir -p "$WORK/lost/sub"
echo "gitdir: $WORK/nowhere" >"$WORK/lost/.git"
run "$WORK" bash "$RULE" "$WORK/lost/sub"
expect "rule: a checkout git cannot open is refused" 2 "TOOL ERROR"
setup git init -q "$WORK/corrupt"
echo "not an index" >"$WORK/corrupt/.git/index"
run "$WORK" bash "$RULE" "$WORK/corrupt"
expect "rule: an unreadable index is refused" 2 "TOOL ERROR"

export GIT_INDEX_FILE="$WORK/no-such-index"
run "$SPARSE" bash "$RULE" "$SPARSE"
expect "rule: an absent GIT_INDEX_FILE is refused" 2 "GIT_INDEX_FILE names an index that is not there"
GIT_INDEX_FILE=""
run "$SPARSE" bash "$RULE" "$SPARSE"
expect "rule: an empty GIT_INDEX_FILE is refused" 2 "GIT_INDEX_FILE names an index that is not there"
GIT_INDEX_FILE=".git/index"
run "$FULL/crates" bash "$RULE" "$FULL"
expect "rule: a GIT_INDEX_FILE that is there passes, as in a commit hook" 0
unset GIT_INDEX_FILE

# ---- 2. the line cap
run "$FULL" bash scripts/check_line_cap.sh
expect "line cap: the full worktree shows the oversized file" 1 "crates/beta/src/big.rs"
run "$SPARSE" bash scripts/check_line_cap.sh
refused "line cap: the sparse worktree is refused"

# ---- 3. the test selection
for mode in "--files crates/alpha/src/f1.rs" "--range HEAD..HEAD" "--files crates/alpha/src/f1.rs --cargo-args"; do
  # shellcheck disable=SC2086  # $mode is a list of plain words
  run "$SPARSE" bash scripts/select-test-crates.sh $mode
  refused "test selection: $mode is refused"
done

# ---- 4. the ADR check
ADR_ARGS="--no-index --require-metadata-from 0002 --extra-dirs docs/*/decisions"
adr() { # <dir> <script>
  set -f
  # shellcheck disable=SC2086  # ADR_ARGS is a list of plain words
  run "$1" bash "$2" $ADR_ARGS
  set +f
}
adr "$FULL" scripts/check_adr.sh
expect "adr: the full worktree shows the violation" 1 "docs/beta/decisions/0002-seed.md"
adr "$SPARSE" scripts/check_adr.sh
refused "adr: the worktree without that directory is refused"
[ ! -e "$SPARSE/docs/beta" ] || bad "adr: docs/beta must be absent from the sparse worktree"
# The skill copy stands in a project without the rule and is not refused.
cp "$SCRIPTS/check_adr.sh" "$SPARSE/docs/adr/check_adr.sh"
adr "$SPARSE" docs/adr/check_adr.sh
expect "adr: a copy without the rule beside it runs as before" 0 "1 ADRs consistent"
rm "$SPARSE/docs/adr/check_adr.sh"
setup cmp "$SCRIPTS/check_adr.sh" "$SCRIPTS/../content/skills/tm-adr/scripts/check_adr.sh"
# A cone below scripts/ keeps scripts/*.sh and leaves scripts/lib out.
setup git -C "$SPARSE" sparse-checkout set --cone scripts/tests crates/alpha docs/adr
[ ! -e "$SPARSE/scripts/lib" ] || bad "adr: scripts/lib must be absent for the next case"
adr "$SPARSE" scripts/check_adr.sh
expect "adr: a tracked rule that is left out refuses" 2 "lib/require_full.sh"
setup git -C "$SPARSE" sparse-checkout set --cone scripts crates/alpha docs/adr

# ---- 5. every gate
for path in "$SCRIPTS"/check*; do
  f="${path##*/}"
  case "$f" in *selftest.sh | *.test.mjs) continue ;; esac
  GATES="${GATES:-} $f"
done
for f in $GATES $ALSO; do
  uses="$(grep -vE '^[[:space:]]*(#|//)' "$SCRIPTS/$f" | grep -c 'require_full')"
  if grep -q "^$f|." <<<"$EXEMPT"; then
    if [ "$uses" -gt 0 ]; then bad "gate: $f uses the rule, so remove its EXEMPT row"; else ok "gate: $f is exempt"; fi
    continue
  fi
  if [ "$uses" -eq 0 ]; then
    bad "gate: $f does not run lib/require_full.sh; add the call before its first work (see the header of that file)"
    continue
  fi
  case "$f" in *.py) with=python3 ;; *.mjs) with=node ;; *) with=bash ;; esac
  # The path is absolute: check_token_drift.mjs runs only when named by its full path.
  # shellcheck disable=SC2046  # args_of prints plain words
  run "$SPARSE" "$with" "$SPARSE/scripts/$f" $(args_of "$f")
  refused "gate: $f is refused"
done
while IFS='|' read -r f _; do
  [ -z "$f" ] || [ -f "$SCRIPTS/$f" ] || bad "EXEMPT names $f, which does not exist"
done <<<"$EXEMPT"

# ---- 6. the refused release scripts wrote nothing
left="$(git -C "$SPARSE" status --porcelain -- crates Cargo.toml Cargo.lock; ls -d "$SPARSE/target" 2>/dev/null)"
if [ -z "$left" ]; then ok "release scripts: no file written"; else bad "release scripts wrote files" "$left"; fi

# ---- 7. the repair that the message names
setup git -C "$SPARSE" sparse-checkout disable
run "$SPARSE" bash scripts/check_line_cap.sh
expect "repair: after sparse-checkout disable the line cap sees the file" 1 "crates/beta/src/big.rs"

echo "check_require_full_selftest: $PASSED passed, $FAILED failed"
[ "$FAILED" -eq 0 ]
