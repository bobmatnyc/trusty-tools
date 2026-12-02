#!/usr/bin/env bash
#
# e2e_assistants_checks.sh — pure check helpers for
# scripts/e2e_assistants_recovery.sh (#12453, M1.5).
#
# Why: "exit non-zero on any miss" and "the evidence names its commit" must be
#   provable without the two built binaries, so the selftest sources these
#   functions and drives them directly.
# What: defines, for a sourcing script that sets ME (a name for messages):
#   fail MSG...             print "ME: FAIL: MSG" on stderr, exit 1
#   questions FILE          the question of every turn in FILE, space-joined
#   expect_turns ID FILE Q...  FILE's questions are exactly Q..., in order;
#                           else fail
#   resolve_commit EXPLICIT SRC_ROOT TA_VERSION
#                           prints the commit: EXPLICIT when non-empty, else
#                           `git -C SRC_ROOT rev-parse HEAD`, else the
#                           revision in TA_VERSION ("name vX (rev, date)"),
#                           else TA_VERSION whole; "unknown" only when all
#                           three sources are empty
#
# Test: scripts/e2e_assistants_recovery_selftest.sh (cases miss-*, commit-*).
# Portability: bash 3.2 (macOS) and bash 5.

fail() {
  echo "${ME:-e2e}: FAIL: $*" >&2
  exit 1
}

questions() {
  [ -f "$1" ] || return 0
  sed -n 's/.*"question":"\([^"]*\)".*/\1/p' "$1" | tr '\n' ' ' | sed 's/ $//'
}

expect_turns() {
  local id="$1" file="$2" got
  shift 2
  got="$(questions "$file")"
  [ "$got" = "$*" ] || fail "$id turn log is [$got], expected [$*]"
}

resolve_commit() {
  local explicit="$1" src="$2" version="$3" sha rev
  if [ -n "$explicit" ]; then
    printf '%s\n' "$explicit"
    return 0
  fi
  if sha="$(git -C "$src" rev-parse HEAD 2>/dev/null)" && [ -n "$sha" ]; then
    printf '%s\n' "$sha"
    return 0
  fi
  rev="$(printf '%s\n' "$version" | sed -n 's/.*(\([0-9a-f]\{7,40\}\)[,)].*/\1/p' | head -n 1)"
  if [ -n "$rev" ]; then
    printf '%s\n' "$rev"
  elif [ -n "$version" ]; then
    printf '%s\n' "$version"
  else
    printf 'unknown\n'
  fi
}
