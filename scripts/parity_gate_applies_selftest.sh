#!/usr/bin/env bash
#
# parity_gate_applies_selftest.sh — cases for scripts/parity_gate_applies.sh
#   (#14240).
#
# Why: a wrong NO skips the comparison gate and nothing else reports it.
# What: builds a throwaway git repo, commits one change per case on top of a
#   base commit, and checks the first word and the exit code of the script.
# Usage: bash scripts/parity_gate_applies_selftest.sh
# Exit: 0 when every case matches; 1 otherwise.
# Test: this IS the test.
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# #7812: re-run under bash when invoked as `zsh <this script>`.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi

set -uo pipefail

SCRIPT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/parity_gate_applies.sh"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAILURES=0
CASES=0

# Keep the caller's git environment out of the throwaway repo.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME=selftest GIT_AUTHOR_EMAIL=selftest@example.com
export GIT_COMMITTER_NAME=selftest GIT_COMMITTER_EMAIL=selftest@example.com

mkdir "$WORK/repo" && cd "$WORK/repo" || exit 1
git init -q . || exit 1
git config core.precomposeunicode false
mkdir -p crates/trusty-architect
echo moved >crates/trusty-architect/moved.rs
git add -A && git commit -qm base || exit 1
BASE="$(git rev-parse HEAD)"

# check NAME WANT_WORD WANT_RC ARGS...
check() {
  local name="$1" want="$2 $3" out rc got
  shift 3
  CASES=$((CASES + 1))
  out="$(bash "$SCRIPT" "$@" 2>/dev/null)"
  rc=$?
  got="$(printf '%s\n' "$out" | head -n 1 | cut -d' ' -f1 | tr -d ':') $rc"
  if [ "$got" = "$want" ]; then
    printf '  ok   %-44s -> %s\n' "$name" "$got"
  else
    FAILURES=$((FAILURES + 1))
    echo "  FAIL: $name: expected '$want', got '$got': $out"
  fi
}

# change PATH: a head commit on top of BASE that adds PATH.
change() {
  git checkout -q --detach "$BASE" || exit 1
  mkdir -p "$(dirname "$1")"
  echo x >"$1"
  git add -A && git commit -qm "$1" || exit 1
}

echo "parity_gate_applies:"
for path in \
  crates/trusty-architect/src/il/mod.rs \
  crates/trusty-architect/README.md \
  python/trusty-architect/scripts/datg.py \
  python/trusty-architect/scripts/datg_store.py \
  python/trusty-architect/scripts/dashboard-db.py \
  python/trusty-architect/scripts/dashboard_derive.py \
  python/trusty-architect/scripts/a_new_module.py \
  python/trusty-architect/scripts/sub/helper.py \
  "crates/trusty-architect/tests/é.json"; do
  change "$path"
  check "$path" YES 1 "$BASE" HEAD
done
for path in \
  docs/a.md \
  python/trusty-architect/scripts/datg-hook.sh \
  python/trusty-architect/scripts/notes.md \
  python/trusty-architect/scripts/datg.py.bak \
  python/trusty-architect/tests/test_datg.py \
  crates/trusty-mpm/src/assets/architect/scripts/datg.py \
  crates/trusty-architect-extra/src/lib.rs; do
  change "$path"
  check "$path" NO 0 "$BASE" HEAD
done

git checkout -q --detach "$BASE" || exit 1
mkdir -p docs && git mv crates/trusty-architect/moved.rs docs/moved.rs &&
  git commit -qm rename || exit 1
check "rename out of the crate" YES 1 "$BASE" HEAD

git checkout -q --detach "$BASE" || exit 1
git rm -q crates/trusty-architect/moved.rs && git commit -qm delete || exit 1
check "delete from the crate" YES 1 "$BASE" HEAD

# change_name PATH: like change, through the index only, so that the name may
# hold bytes the file system refuses.
change_name() {
  git checkout -qf --detach "$BASE" || exit 1
  git update-index --add --cacheinfo "100644,$BLOB,$1" &&
    git commit -qm odd-name || exit 1
}
BLOB="$(git rev-parse "$BASE:crates/trusty-architect/moved.rs")"
SCRIPTS=python/trusty-architect/scripts

for path in \
  $SCRIPTS/$'a\nb.py' \
  $SCRIPTS/$'\nb.py' \
  $SCRIPTS/$'a.py\n' \
  $'x\n'$SCRIPTS/a.py \
  crates/trusty-architect/$'a\nb.rs' \
  $SCRIPTS/$'a\xff.py' \
  crates/trusty-architect/$'a\xff.rs'; do
  change_name "$path"
  check "$(printf '%q' "$path")" YES 1 "$BASE" HEAD
done
change_name docs/$'a\xff.md'
check "invalid UTF-8 outside the trigger" NO 0 "$BASE" HEAD

# The merge base: a change on the base side only, since the branch point.
change crates/trusty-architect/base_only.rs
SIDE="$(git rev-parse HEAD)"
change docs/head_only.md
check "changed on the base side only" NO 0 "$SIDE" HEAD

# A failing tool, on a range that otherwise answers NO.
mkdir "$WORK/no-grep" "$WORK/no-git"
printf '#!/bin/sh\nexit 2\n' >"$WORK/no-grep/grep"
printf '#!/bin/sh\nprintf "docs/a.md\\000"\nexit 128\n' >"$WORK/no-git/git"
chmod +x "$WORK/no-grep/grep" "$WORK/no-git/git"
PATH="$WORK/no-grep:$PATH" check "failing grep" YES 1 "$BASE" HEAD
PATH="$WORK/no-git:$PATH" check "failing git behind the pipe" YES 1 "$BASE" HEAD

check "empty range" YES 1 "$BASE" "$BASE"
check "unreadable base ref" YES 1 no-such-ref HEAD
check "unreadable head ref" YES 1 "$BASE" no-such-ref
check "empty base argument" YES 1 "" HEAD
check "one argument" YES 1 "$BASE"

if [ "$FAILURES" -ne 0 ]; then
  echo "parity_gate_applies_selftest: FAILED $FAILURES of $CASES"
  exit 1
fi
echo "parity_gate_applies_selftest: all $CASES cases passed."
