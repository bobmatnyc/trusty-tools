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
#                           the binary's revision in TA_VERSION
#                           ("name vX (rev[-dirty], date)"); when the checkout
#                           HEAD (git -C SRC_ROOT) is known and differs, it
#                           adds "[MISMATCH: ...]" naming both. HEAD alone is
#                           used only when TA_VERSION has no revision, then
#                           TA_VERSION whole; "unknown" only with no source
#   bounded_run TENTHS OUT ERR CMD...  run CMD at most TENTHS/10 s; 124 on
#                           timeout (TERM, then KILL)
#
# Test: scripts/e2e_assistants_recovery_selftest.sh (cases miss-*, commit-*, bounded-*).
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
  local explicit="$1" src="$2" version="$3" head="" rev base
  if [ -n "$explicit" ]; then
    printf '%s\n' "$explicit"
    return 0
  fi
  head="$(git -C "$src" rev-parse HEAD 2>/dev/null || true)"
  rev="$(printf '%s\n' "$version" | sed -n 's/.*(\([0-9a-f]\{7,40\}\(-dirty\)\{0,1\}\)[,)].*/\1/p' | head -n 1)"
  if [ -n "$rev" ]; then
    base="${rev%-dirty}"
    case "$head" in
      '') printf '%s\n' "$rev" ;;
      "$base"*) printf '%s\n' "$rev" ;;
      *) printf '%s [MISMATCH: binary built from %s, checkout HEAD is %s]\n' "$rev" "$rev" "$head" ;;
    esac
  elif [ -n "$head" ]; then
    printf '%s\n' "$head"
  elif [ -n "$version" ]; then
    printf '%s\n' "$version"
  else
    printf 'unknown\n'
  fi
}

# bounded_run TENTHS OUT ERR CMD...: run CMD (stdout to OUT, stderr to ERR) in
# the background, at most TENTHS tenths of a second. Returns CMD's status, or
# 124 after TERM (then KILL) on timeout. BOUNDED_PID names the child while it
# runs, so a caller's teardown can stop it.
BOUNDED_PID=""
bounded_run() {
  local tenths="$1" out="$2" err="$3" i=0 rc=0
  shift 3
  "$@" > "$out" 2> "$err" 9>&- &
  BOUNDED_PID=$!
  while [ "$i" -lt "$tenths" ] && kill -0 "$BOUNDED_PID" 2>/dev/null; do
    sleep 0.1
    i=$((i + 1))
  done
  if kill -0 "$BOUNDED_PID" 2>/dev/null; then
    kill -TERM "$BOUNDED_PID" 2>/dev/null || true
    sleep 1
    kill -KILL "$BOUNDED_PID" 2>/dev/null || true
    wait "$BOUNDED_PID" 2>/dev/null || true
    BOUNDED_PID=""
    return 124
  fi
  wait "$BOUNDED_PID" || rc=$?
  BOUNDED_PID=""
  return "$rc"
}
