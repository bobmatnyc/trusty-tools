#!/bin/bash
# Why: Parakeet must be proven with its real model before the user gets it. Optional, and only on another Mac.
# What: remote-model-test.sh <source.tar> <sha256>. Builds engine-check, speaks three English texts into files
# (no loudspeaker, no microphone), and runs it twice. Run 1 downloads the model, 464 MB from huggingface.co, checks all
# sums, loads it and recognizes the texts. Run 2 is a new process without any network. Prints all times, both times of
# prepare() with the model of the Mac, and sizes, and deletes what it made. Network: github.com for FluidAudio, huggingface.co and *.hf.co for the model.
# Test: exit 0 only when both runs end with ENGINE CHECK PASSED.
set -euo pipefail
umask 077
[ $# -eq 2 ] || { echo "usage: $0 <source.tar> <sha256>" >&2; exit 64; }
fail() { echo "REFUSED: $1" >&2; exit 2; }

echo "macOS $(sw_vers -productVersion), $(sysctl -n machdep.cpu.brand_string), $(($(sysctl -n hw.memsize) >> 30)) GB"
[ "$(uname -m)" = arm64 ] || fail "the test needs Apple silicon."
[ "$(sw_vers -productVersion | cut -d. -f1)" -ge 26 ] || fail "the app needs macOS 26."
for name in xcodebuild swift-build swift-test engine-check; do
  if pgrep -x "$name" >/dev/null; then fail "$name is running."; fi
done
[ "$(shasum -a 256 "$1" | cut -d' ' -f1)" = "$2" ] || fail "the sum of the source does not match."
[ "$(df -g "${TMPDIR:-/tmp}" | awk 'NR == 2 { print $4 }')" -ge 10 ] || fail "10 GB must be free."
voices=$(say -v '?')
grep -q '^Samantha .*en_US' <<<"$voices" || fail "the English voice Samantha is missing."
# Core ML keeps its prepared model here, under the name of the program. A new name each time, also in the signature, so
# that the first prepare() is that of a program which never loaded the model.
name="engine-check-$(date +%s)"
cache="$HOME/Library/Caches/$name"
[ ! -e "$cache" ] || fail "$cache is there already; this test deletes only what it made."

work=$(mktemp -d "${TMPDIR:-/tmp}/trusty-voice-model.XXXXXX")
trap 'rm -rf "$work" "$cache"' EXIT
tar -xf "$1" -C "$work"
cd "$work/assistants-app-native/TrustyVoiceMac"

# limited <seconds> <command>: the command gets its own process group, which ends in time.
limited() {
  /usr/bin/perl -e '
    my $limit = shift;
    my $child = fork() // die "fork";
    if (!$child) { setpgrp(0, 0); exec @ARGV or exit 127 }
    $SIG{ALRM} = sub { kill "TERM", -$child; sleep 5; kill "KILL", -$child; print STDERR "HARD END\n"; exit 124 };
    $SIG{INT} = $SIG{TERM} = sub { kill "TERM", -$child; exit 130 };
    alarm $limit;
    waitpid($child, 0);
    exit($? & 127 ? 1 : $? >> 8);
  ' "$@"
}

started=$(date +%s)
if ! limited 2700 nice -n 15 swift build -c release -j 2 --product engine-check --cache-path "$work/cache" >"$work/log" 2>&1; then
  tail -n 40 "$work/log"
  echo "FAILED: the build." >&2
  exit 1
fi
echo "TIME release build with FluidAudio: $(($(date +%s) - started)) s"
tool=.build/release/engine-check
echo "SIZE of the program: $(($(stat -f %z "$tool") / 1000)) kB"
cp "$tool" "$work/$name"
tool="$work/$name"
codesign --force --sign - --identifier "$name" "$tool" 2>/dev/null

mkdir "$work/samples"
speak() {
  printf '%s\n' "$2" >"$work/samples/$1.txt"
  say -v Samantha -f "$work/samples/$1.txt" -o "$work/samples/$1.wav" --file-format=WAVE --data-format=LEI16@16000
  echo "SAMPLE $1: $(afinfo "$work/samples/$1.wav" | awk '/estimated duration/ { print $3 }') s"
}
speak a-short "Please send the report on Monday morning."
speak b-middle "The meeting starts after lunch. We will talk about the new garden, the old bridge and the train to the city. Bring your notes and a warm coat."
# Longer than the 15 seconds that the model takes at once.
speak c-long "Last summer we walked along the river for a whole week. The weather was warm, and every evening we cooked a simple meal near the water. My brother carried the tent, and I carried the food. On the third day we met an old farmer who showed us a shorter way through the hills. He told us many stories about his village, about the hard winter when the road was closed, and about the children who built a boat from an old door. When we came home, we were tired but very happy, and we decided to go again next year."

models="$work/models"
code=0
echo "RUN 1: download, first load, clips"
limited 2400 "$tool" "$models" "$work/samples" download 2>&1 | tee "$work/run1" || code=1
if [ "$code" -eq 0 ]; then
  echo "SIZE of the model: $(du -sk "$models" | cut -f1) kB; prepared by Core ML: $(du -sk "$cache" 2>/dev/null | cut -f1 || true) kB"
  echo "RUN 2: new process, no network, clips, removal"
  limited 1200 /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network-outbound (remote ip))' \
    "$tool" "$models" "$work/samples" remove 2>&1 | tee "$work/run2" || code=1
fi
# prepared <run> <text>: the time of prepare(), with the checksums of 464 MB in it.
prepared() {
  local seconds
  seconds=$(sed -nE 's/^TIME prepare, checksums and load: (.*)$/\1/p' "$work/$1" 2>/dev/null || true)
  echo "PREPARE $2: ${seconds:-no value} ($(sysctl -n hw.model), macOS $(sw_vers -productVersion))"
}
prepared run1 "first time in this program"
prepared run2 "again, in a new process of this program"
echo "The first value can still be too small: macOS has a cache of its own for the Neural Engine, and whether it knows"
echo "this model from another program on this Mac cannot be seen from here."
[ ! -d "$models/Parakeet" ] || echo "the model folder is deleted with the work folder"
if [ "$code" -ne 0 ]; then
  echo "FAILED" >&2
  exit 1
fi
echo "PASSED"
