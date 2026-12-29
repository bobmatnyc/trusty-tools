#!/bin/bash
# Why: a wrong count once hid two of three test targets.
# What: lets remote-test.sh judge saved text. Needs no compiler.
set -euo pipefail
cd "$(dirname "$0")"
log=$(mktemp)
trap 'rm -f "$log"' EXIT
one=$'\033[1;32m✔\033[0m Test run with 118 tests in 9 suites passed after 0.244 seconds.'
two='✔ Test run with 26 tests in 4 suites passed after 0.325 seconds.'
three='✔ Test run with 1 test in 1 suite passed after 0.001 seconds.'
bad='✘ Test run with 26 tests in 4 suites failed after 0.325 seconds with 2 issues.'
known='✔ Test run with 26 tests in 4 suites passed after 0.325 seconds with 1 known issue.'
# check <name> <wanted exit> <targets> <tests> <exit code of swift test> <line>...
check() {
  local name=$1 wanted=$2 targets=$3 tests=$4 code=$5 got=0
  shift 5
  printf 'Building\n' >"$log"
  if [ $# -gt 0 ]; then printf '%s\n' "$@" >>"$log"; fi
  ./remote-test.sh --count "$log" "$targets" "$tests" "$code" >/dev/null 2>&1 || got=$?
  if [ "$got" -ne "$wanted" ]; then echo "WRONG: $name, exit $got" >&2; exit 1; fi
  echo "ok: $name"
}
check "one target" 0 1 118 0 "$one"
check "three targets" 0 3 145 0 "$one" "$two" "$three"
check "one of three failed" 1 3 145 1 "$one" "$bad" "$three"
check "one failed, but exit code 0" 1 3 145 0 "$one" "$bad" "$three"
check "one missing" 1 3 145 0 "$one" "$two"
check "one missing, but the sum is right" 1 3 144 0 "$one" "$two"
check "a line too many" 1 3 146 0 "$one" "$two" "$three" "$three"
check "a test too few" 1 3 146 0 "$one" "$two" "$three"
check "a known issue" 1 1 26 0 "$known"
check "a skipped test" 1 1 118 0 "$one" '➜ Test later() skipped.'
check "all passed, but another exit code" 1 1 118 1 "$one"
check "no result" 1 3 145 1
echo "all counts are right"
