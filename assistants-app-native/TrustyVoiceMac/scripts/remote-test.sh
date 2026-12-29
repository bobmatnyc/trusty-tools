#!/bin/bash
# Why: another Mac can run the tests without a checkout, a microphone or a permission.
# What: remote-test.sh <source.tar> <sha256> [TrustyVoiceMac|TrustyVoiceParakeet]. Without a name it is the Mac app. Unpacks into its own folder, runs all tests and prints
# the counts. Exit 0 only when every test in the source ran and passed. Opens no window, sends no key.
# Network: swift fetches FluidAudio, WhisperKit and its swift-argument-parser from github.com, at the revisions in
# Package.swift. No model.
# Each test target gives its own line; all must be there and passed. After a failure each target runs alone, so that
# every failed test has its name in the output.
# `remote-test.sh --count <log> <targets> <expected> <exit code>` only judges a saved log.
# Test: scripts/test-remote-count.sh; a wrong sum, an old macOS, a running build or a missing test ends it with an error.
set -euo pipefail
umask 077

# One line for each test target. Exit 0 only when all targets are there and passed, and their sum is right.
count() {
  local lines sum=0 found=0 bad=0 number line
  lines=$(sed $'s/\033\\[[0-9;]*m//g' "$1" | grep -E 'Test run with [0-9]+ tests?' || true)
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    echo "target: $line"
    number=$(printf '%s' "$line" | sed -nE 's/.*Test run with ([0-9]+) tests?.*/\1/p')
    found=$((found + 1)) sum=$((sum + number))
    if [[ $line != *" passed after "* || $line == *issue* ]]; then bad=$((bad + 1)); fi
  done <<<"$lines"
  echo "targets in the source: $2, with a result: $found, not passed: $bad"
  echo "tests in the source: $3, ran: $sum, exit: $4"
  if [ "$4" -ne 0 ] || [ "$found" -ne "$2" ] || [ "$bad" -ne 0 ] || [ "$sum" -ne "$3" ] || grep -qE ' skipped' "$1"; then
    echo "FAILED: not every test of every target ran and passed." >&2
    return 1
  fi
  echo "PASSED"
}
if [ "${1:-}" = --count ] && [ $# -eq 5 ]; then
  count "$2" "$3" "$4" "$5"
  exit
fi
package=${3:-TrustyVoiceMac}
if { [ $# -ne 2 ] && [ $# -ne 3 ]; } || [[ ! $package =~ ^TrustyVoice(Mac|Parakeet)$ ]]; then
  echo "usage: $0 <source.tar> <sha256> [TrustyVoiceMac|TrustyVoiceParakeet]" >&2
  exit 64
fi
fail() { echo "REFUSED: $1" >&2; exit 2; }

echo "macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion))"
xcodebuild -version || fail "Xcode is missing."
swift --version 2>&1 | head -2
[ "$(sw_vers -productVersion | cut -d. -f1)" -ge 26 ] || fail "the app needs macOS 26."
[ "$(xcrun --sdk macosx --show-sdk-version | cut -d. -f1)" -ge 26 ] || fail "the build needs the macOS 26 SDK."
for name in xcodebuild swift-build swift-test; do
  if pgrep -x "$name" >/dev/null; then fail "$name is running."; fi
done
[ "$(shasum -a 256 "$1" | cut -d' ' -f1)" = "$2" ] || fail "the sum of the source does not match."

work=$(mktemp -d "${TMPDIR:-/tmp}/trusty-voice-mac.XXXXXX")
trap 'rm -rf "$work"' EXIT
tar -xf "$1" -C "$work"
cd "$work/assistants-app-native/$package"
expected=$(cat Tests/*/*.swift | grep -c '@Test')
targets=()
for folder in Tests/*/; do targets+=("$(basename "$folder")"); done
[ "$(grep -c '\.testTarget(' Package.swift)" -eq "${#targets[@]}" ] || fail "Package.swift and Tests have different targets."
started=$(date +%s)
# The tests get their own process group, which ends after 45 minutes at the latest: FluidAudio is large.
run_tests() {
  /usr/bin/perl -e '
  my $child = fork() // die "fork";
  if (!$child) { setpgrp(0, 0); exec @ARGV or exit 127 }
  $SIG{ALRM} = sub { kill "TERM", -$child; sleep 5; kill "KILL", -$child; print STDERR "HARD END\n"; exit 124 };
  $SIG{INT} = $SIG{TERM} = sub { kill "TERM", -$child; exit 130 };
  alarm 2700;
  waitpid($child, 0);
  exit($? & 127 ? 1 : $? >> 8);
' nice -n 15 swift test -j 2 --cache-path "$work/cache" "$@"
}
code=0
run_tests >"$work/log" 2>&1 || code=$?

grep -E 'error:|warning:|✘|recorded an issue|HARD END' "$work/log" | head -60 || true
echo "seconds: $(($(date +%s) - started))"
if count "$work/log" "${#targets[@]}" "$expected" "$code"; then exit 0; fi

# Without a result there was no build, and running again cannot help.
if grep -qE 'Test run with [0-9]+ test' "$work/log"; then
  echo "each target alone, only to name the failed tests:"
  for target in "${targets[@]}"; do
    own=0
    run_tests --skip-build --filter "^$target\\." >"$work/log-$target" 2>&1 || own=$?
    wanted=$(cat "Tests/$target"/*.swift | grep -c '@Test' || true)
    ran=$(sed $'s/\033\\[[0-9;]*m//g' "$work/log-$target" | sed -nE 's/.*Test run with ([0-9]+) tests?.*/\1/p' | sort -n | tail -1)
    echo "$target: tests in the source: $wanted, ran: ${ran:-0}, exit: $own"
  done
  echo "failed tests:"
  # A name stands in `Test name()` or `Test name(argument:)`.
  cat "$work/log" "$work"/log-* | sed $'s/\033\\[[0-9;]*m//g' |
    sed -nE 's/.*✘ Test ([A-Za-z0-9_]+)\(.*(failed after|recorded an issue).*/  \1/p' | sort | uniq
fi
echo "the last 60 lines of the log:"
tail -n 60 "$work/log"
exit 1
