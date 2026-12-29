#!/bin/bash
# Why: the look of the round trace can be judged from a picture before anyone opens the app.
# What: remote-scope-preview.sh <source.tar> <sha256> <new folder>. Builds scope-preview, which makes its sounds itself
# and writes scope-dark.png and scope-light.png into the folder. No microphone, window or permission.
# Network: swift fetches the package FluidAudio from github.com at the revision in Package.swift. No model.
# Test: exit 0 only when both pictures are there.
set -euo pipefail
umask 077
[ $# -eq 3 ] || { echo "usage: $0 <source.tar> <sha256> <new folder>" >&2; exit 64; }
fail() { echo "REFUSED: $1" >&2; exit 2; }
[ "$(sw_vers -productVersion | cut -d. -f1)" -ge 26 ] || fail "the app needs macOS 26."
for name in xcodebuild swift-build swift-test; do
  if pgrep -x "$name" >/dev/null; then fail "$name is running."; fi
done
[ "$(shasum -a 256 "$1" | cut -d' ' -f1)" = "$2" ] || fail "the sum of the source does not match."
mkdir "$3" || fail "the folder for the pictures must be new."
pictures=$(cd "$3" && pwd)

work=$(mktemp -d "${TMPDIR:-/tmp}/trusty-voice-scope.XXXXXX")
trap 'rm -rf "$work"' EXIT
tar -xf "$1" -C "$work"
cd "$work/assistants-app-native/TrustyVoiceMac"
if ! nice -n 15 swift build -j 2 --product scope-preview --cache-path "$work/cache" >"$work/log" 2>&1; then
  tail -n 40 "$work/log"
  echo "FAILED: the build." >&2
  exit 1
fi
.build/debug/scope-preview "$pictures"
[ -s "$pictures/scope-dark.png" ] && [ -s "$pictures/scope-light.png" ] || { echo "FAILED: a picture is missing." >&2; exit 1; }
echo "PASSED: $pictures"
