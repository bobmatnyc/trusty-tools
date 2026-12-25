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
#   applies. Wrong arguments, an unreadable file list and an empty one are YES.
# Test: scripts/parity_gate_applies_selftest.sh
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# #7812: re-run under bash when invoked as `zsh <this script>`.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi

set -uo pipefail

if [ "$#" -ne 2 ] || [ -z "$1" ] || [ -z "$2" ]; then
  echo "YES: usage: parity_gate_applies.sh <base> <head>"
  exit 1
fi

# -z keeps git from quoting unusual paths, which would hide them from the match.
files=$(git diff --name-only --no-renames --no-relative -z "$1...$2" -- | tr '\0' '\n') || {
  echo "YES: file list not readable"
  exit 1
}
[ -n "$files" ] || { echo "YES: empty file list"; exit 1; }

hit=$(printf '%s\n' "$files" | grep -E '^crates/trusty-architect/|^python/trusty-architect/(.*/)?(datg|datg_read|dashboard-db|ilio)\.py$')
rc=$?
[ "$rc" -le 1 ] || { echo "YES: file list not matched (grep exit $rc)"; exit 1; }

n=$(printf '%s\n' "$files" | wc -l | tr -d ' ')
if [ -n "$hit" ]; then
  echo "YES ($n files):"
  printf '%s\n' "$hit"
  exit 1
fi
echo "NO: none of $n changed files is in crates/trusty-architect or a ledger script (datg.py, datg_read.py, dashboard-db.py, ilio.py)"
