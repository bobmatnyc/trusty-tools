#!/usr/bin/env bash
#
# parity_gate_applies.sh — does a change need the ledger comparison (parity)
#   gate? (#14240)
#
# Why: the gate runs outside CI, so its trigger must give one answer for one
#   range.
# What: reads the files changed since the merge base of <base> and <head>.
#   The trigger is stated in docs/specs/DOC-98-tiered-testing.md, section 1.1;
#   change the two together. Renames are read as a delete plus an add, so both
#   paths count.
# Usage: bash scripts/parity_gate_applies.sh <base> <head>
# Exit: 0 and "NO: ..." when the gate does not apply; 1 and "YES ..." when it
#   applies. Wrong arguments, an unreadable file list, an empty one and a path
#   with a newline in its name are YES.
# Test: scripts/parity_gate_applies_selftest.sh
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# #7812: re-run under bash when invoked as `zsh <this script>`.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi

set -uo pipefail
# Paths are bytes: a name that is not valid UTF-8 must still match.
export LC_ALL=C

if [ "$#" -ne 2 ] || [ -z "$1" ] || [ -z "$2" ]; then
  echo "YES: usage: parity_gate_applies.sh <base> <head>"
  exit 1
fi

# -z keeps git from quoting unusual paths, which would hide them from the match.
# A newline inside a name becomes byte 002, so one path stays one line.
files=$(git diff --name-only --no-renames --no-relative -z "$1...$2" -- | tr '\n\0' '\002\n') || {
  echo "YES: file list not readable"
  exit 1
}
[ -n "$files" ] || { echo "YES: empty file list"; exit 1; }

odd=$'\002'
hit=$(printf '%s\n' "$files" | grep -a -E "^crates/trusty-architect/|^python/trusty-architect/scripts/.*\.py\$|$odd")
rc=$?
[ "$rc" -le 1 ] || { echo "YES: file list not matched (grep exit $rc)"; exit 1; }

n=$(printf '%s\n' "$files" | wc -l | tr -d ' ')
if [ -n "$hit" ]; then
  echo "YES ($n files):"
  printf '%s\n' "$hit"
  exit 1
fi
echo "NO: none of $n changed files is in crates/trusty-architect and none is a .py file under python/trusty-architect/scripts"
