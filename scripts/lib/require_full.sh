#!/usr/bin/env bash
#
# require_full.sh <dir> — refuse a worktree that sparse checkout left incomplete.
#
# Why: a gate that reads the files on disk covers less in a sparse worktree and
#   can still exit 0 (#14249). This file is the one place that holds the rule.
# What: exit 0 when <dir> is in a git checkout with every tracked file present,
#   and when <dir> is in no git checkout at all (an exported tree). Exit 2 when
#   a tracked file is left out (the skip-worktree bit is set and the file is
#   absent), when git cannot read a checkout that is there, and when
#   GIT_INDEX_FILE names an absent file, which git reads as an empty index.
# Usage: a gate runs it before its first work and before any cargo call:
#     bash "$SCRIPT_DIR/lib/require_full.sh" "$REPO_ROOT" || exit 2 # #14249
#   Python and Node gates run the same command as a subprocess. It is run, not
#   sourced, so a missing copy fails the gate as well.
# Test: scripts/check_require_full_selftest.sh, which also fails for a
#   scripts/check* gate that neither runs this file nor is listed as exempt.

set -uo pipefail

dir="${1:-}"

refuse() {
  printf 'REFUSED: %s\n' "$@" >&2
  exit 2
}

[ -n "$dir" ] && [ -d "$dir" ] || refuse "require_full.sh: '$dir' is not a directory"

if top="$(git -C "$dir" rev-parse --show-toplevel 2>/dev/null)" && [ -n "$top" ]; then
  # Git reads a relative GIT_INDEX_FILE from the top of the worktree.
  if [ -n "${GIT_INDEX_FILE+set}" ] && ! (cd "$top" && [ -f "$GIT_INDEX_FILE" ]); then
    refuse "GIT_INDEX_FILE names an index that is not there ($GIT_INDEX_FILE), so it is unknown whether files are left out" \
      "unset GIT_INDEX_FILE, then run the check again"
  fi
  index="$(git -C "$top" -c core.quotePath=false ls-files -v)" ||
    refuse "TOOL ERROR: git ls-files failed in $top, so it is unknown whether files are left out"
  # S (s with assume-unchanged) marks the skip-worktree bit that sparse checkout sets.
  while IFS= read -r line; do
    case "$line" in [Ss]" "*) path="${line#? }" ;; *) continue ;; esac
    [ -e "$top/$path" ] || [ -L "$top/$path" ] ||
      refuse "sparse checkout leaves tracked files out of $top (for example $path), so this check would not cover them" \
        "make the worktree full, then run the check again: git sparse-checkout disable"
  done <<<"$index"
  exit 0
fi

# git gave no answer. That is fine only where there is no checkout.
[ -z "${GIT_DIR:-}" ] || refuse "TOOL ERROR: git cannot read the checkout that GIT_DIR names ($GIT_DIR)"
up="$(cd "$dir" && pwd -P)" || refuse "cannot enter $dir"
while :; do
  if [ -e "$up/.git" ] || [ -L "$up/.git" ]; then
    refuse "TOOL ERROR: git cannot read the checkout at $up; run: git -C $up status"
  fi
  [ "$up" != "/" ] || exit 0
  up="${up%/*}"
  up="${up:-/}"
done
