#!/bin/bash
# Why: the Mac that gets the app must sometimes not compile. Another Mac makes the program there, and build.sh packs and signs it here.
# What: remote-program.sh <source.tar> <sha256> <new folder>. The tar is a `git archive` of a commit. Compiles the app
# target as build.sh does and puts only the program into the folder. Prints both sums and the command for that Mac.
# Runs no test and signs nothing. Network: swift fetches the same packages from github.com as in remote-test.sh.
# Test: scripts/test-remote-program.sh.
set -euo pipefail
umask 077
[ $# -eq 3 ] || { echo "usage: $0 <source.tar> <sha256> <new folder>" >&2; exit 64; }
fail() { echo "REFUSED: $1" >&2; exit 2; }
sum() { shasum -a 256 "$1" | cut -d' ' -f1; }
[ "$(sum "$1")" = "$2" ] || fail "the sum of the source does not match."
commit=$(git get-tar-commit-id <"$1") || fail "the source names no commit."
[ "$(uname -m)" = arm64 ] || fail "the program must be for Apple silicon."
for name in xcodebuild swift-build swift-test; do
  if pgrep -x "$name" >/dev/null; then fail "$name is running."; fi
done
mkdir "$3" || fail "the folder must be new."
out=$(cd "$3" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/trusty-voice-program.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
tar -xf "$1" -C "$work"
echo "macOS $(sw_vers -productVersion), $(xcodebuild -version | paste -sd ' ' -)"
cd "$work/assistants-app-native/TrustyVoiceMac"
nice -n 15 swift build -c release -j 2 --cache-path "$work/cache" --product TrustyVoiceMac >"$work/log" 2>&1 ||
  { tail -n 60 "$work/log"; echo "FAILED: no program." >&2; exit 1; }
cp .build/release/TrustyVoiceMac "$out/TrustyVoiceMac"
program=$(sum "$out/TrustyVoiceMac")
echo "commit:  $commit"
echo "source:  $2"
echo "program: $program"
echo "On the Mac that gets the app, with both files there:"
echo "TRUSTY_VOICE_SIGN=developer scripts/build.sh <stage> <TrustyVoiceMac> $program <source.tar> $2"
