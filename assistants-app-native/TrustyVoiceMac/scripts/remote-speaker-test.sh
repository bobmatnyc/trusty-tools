#!/bin/bash
# Why: the speaker labels must be measured on sound with known turns, with the code of the app. Optional, and only on another Mac.
# What: remote-speaker-test.sh <source.tar> <sha256> [apple-download]. Builds speaker-check and labels
#   1. three generated voices (macOS `say`, into files, no loudspeaker): only proves that the steps work together;
#   2. ten minutes of the meeting ES2004a of the AMI Meeting Corpus, all headsets mixed into one channel.
# 1 and 2 twice: with the words of the reference, without any network, then with Apple's recognition as in the app.
# macOS downloads Apple's English speech files only with `apple-download`; without them that half is left out.
#   3. the speaker step alone on the meeting repeated to 2:59:50, only for its time and memory.
# Prints numbers and the peak memory of each run, sets no limit for the quality, and deletes what it made. No microphone.
# Network: github.com (FluidAudio), huggingface.co and *.hf.co (models, 21.6 MB, checked sums), groups.inf.ed.ac.uk (sample, 56.5 MB).
# The sample, sound and annotations: AMI Meeting Corpus, CC BY 4.0, https://groups.inf.ed.ac.uk/ami/corpus/license.shtml
# Test: exit 0 only when every run ends with SPEAKER CHECK RAN.
set -euo pipefail
umask 077
[ $# -eq 2 ] || { [ $# -eq 3 ] && [ "$3" = apple-download ]; } || { echo "usage: $0 <source.tar> <sha256> [apple-download]" >&2; exit 64; }
fail() { echo "REFUSED: $1" >&2; exit 2; }
download=${3:+download}

AMI=https://groups.inf.ed.ac.uk/ami
MEETING=ES2004a FROM=300 TO=900
SOUND="$AMI/AMICorpusMirror/amicorpus/$MEETING/audio/$MEETING.Mix-Headset.wav" SOUND_BYTES=33579394
NOTES="$AMI/AMICorpusAnnotations/ami_public_manual_1.6.2.zip" NOTES_BYTES=22887865
# The source publishes no sums. The first run prints them; put them here, and later runs refuse any other file.
SOUND_SUM="" NOTES_SUM=""

echo "macOS $(sw_vers -productVersion), $(sysctl -n machdep.cpu.brand_string), $(($(sysctl -n hw.memsize) >> 30)) GB"
[ "$(uname -m)" = arm64 ] || fail "the test needs Apple silicon."
[ "$(sw_vers -productVersion | cut -d. -f1)" -ge 26 ] || fail "the app needs macOS 26."
for name in xcodebuild swift-build swift-test speaker-check; do
  if pgrep -x "$name" >/dev/null; then fail "$name is running."; fi
done
[ "$(shasum -a 256 "$1" | cut -d' ' -f1)" = "$2" ] || fail "the sum of the source does not match."
[ "$(df -g "${TMPDIR:-/tmp}" | awk 'NR == 2 { print $4 }')" -ge 10 ] || fail "10 GB must be free."
voices=$(say -v '?')
for name in Samantha Daniel Karen; do
  grep -q "^$name .*en_" <<<"$voices" || fail "the English voice $name is missing."
done
# Core ML keeps its prepared models here, under the name of the program.
cache="$HOME/Library/Caches/speaker-check"
[ ! -e "$cache" ] || fail "$cache is there already; this test deletes only what it made."

work=$(mktemp -d "${TMPDIR:-/tmp}/trusty-voice-speakers.XXXXXX")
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

# get <address> <file> <bytes> <sum or nothing>
get() {
  curl -fsS --proto '=https' --retry 3 --max-time 1200 -A curl -o "$2" "$1" || { echo "FAILED: $1 was not downloaded." >&2; exit 1; }
  local bytes sum
  bytes=$(stat -f %z "$2")
  sum=$(shasum -a 256 "$2" | cut -d' ' -f1)
  echo "SAMPLE $1: $bytes bytes, SHA-256 $sum"
  [ "$bytes" -eq "$3" ] || fail "the sample does not have the expected $3 bytes."
  [ -z "$4" ] || [ "$sum" = "$4" ] || fail "the sum of the sample does not match."
}

started=$(date +%s)
if ! limited 2700 nice -n 15 swift build -c release -j 2 --product speaker-check --cache-path "$work/cache" >"$work/log" 2>&1; then
  tail -n 40 "$work/log"
  echo "FAILED: the build." >&2
  exit 1
fi
echo "TIME release build with FluidAudio: $(($(date +%s) - started)) s"
tool=.build/release/speaker-check
models="$work/assistants-app-native/TrustyVoice"
limited 900 "$models/scripts/speaker_models.sh" fetch | tail -n 1

# speaker-check works in "$work/check", so the trap also deletes what a run leaves that the time limit ends.
mkdir "$work/voices" "$work/notes" "$work/check"
number=0
speak() {
  number=$((number + 1))
  local clip
  clip="$work/voices/$(printf %02d "$number")-$1"
  printf '%s\n' "$2" >"$clip.txt"
  say -v "$1" -f "$clip.txt" -o "$clip.wav" --file-format=WAVE --data-format=LEI16@16000
}
speak Samantha "Good morning. Let us start with the plan for the new garden. I think that we should plant the trees before the winter comes."
speak Daniel "I agree with that, but the ground near the old wall is too wet. We need to dig a channel first, and that takes about two weeks."
speak Karen "My brother can help us with the digging. He has a small machine, and he is free from Monday until the end of the month."
speak Samantha "That is very kind of him. Please ask him what the machine costs for each day, so that we can write it into the plan."
speak Karen "I will call him this evening and send both of you a message. Do we also want a bench under the big tree?"
speak Daniel "Yes, a bench would be good. My neighbour builds them from old wood, and they last for many years without any paint."

get "$SOUND" "$work/meeting.wav" "$SOUND_BYTES" "$SOUND_SUM"
get "$NOTES" "$work/notes.zip" "$NOTES_BYTES" "$NOTES_SUM"
unzip -q "$work/notes.zip" "words/$MEETING.*" "segments/$MEETING.*" -d "$work/notes"

code=0
without_apple=
offline='(version 1)(allow default)(deny network-outbound (remote ip))'
# memory: the peak of the last run. The work that macOS does in other processes, such as the Neural Engine, is not in it.
memory() {
  awk '/peak memory footprint/ { f = $1 } /maximum resident set size/ { r = $1 }
    END { printf "PEAK MEMORY: footprint %d MB, resident %d MB\n", f / 1000000, r / 1000000 }' "$work/memory"
}
# label <name> <arguments of speaker-check>
label() {
  local name=$1
  shift
  local mode=$1
  shift
  echo "=== $name, words of the reference, no network"
  if limited 1800 /usr/bin/time -l -o "$work/memory" /usr/bin/sandbox-exec -p "$offline" \
    "$tool" "$mode" "$work/check" "$@" given 2>&1 | tee "$work/run"; then memory; else code=1; fi
  echo "=== $name, Apple's recognition"
  # shellcheck disable=SC2086 # `download` is one word or nothing.
  if limited 1800 /usr/bin/time -l -o "$work/memory" "$tool" "$mode" "$work/check" "$@" apple $download 2>&1 | tee "$work/run"; then
    memory
  else
    if grep -q "speech files for en_US are missing" "$work/run"; then without_apple=yes; else code=1; fi
  fi
}
label "Generated voices" voices "$models" "$work/voices"
label "AMI $MEETING, seconds $FROM to $TO" ami "$models" "$work/meeting.wav" "$work/notes" "$MEETING" "$FROM" "$TO"

echo "=== 2:59:50 of sound, speaker step only, no network"
long="$work/check/long.wav"
if limited 600 "$tool" repeat "$work/meeting.wav" 10790 "$long" &&
  limited 3600 /usr/bin/time -l -o "$work/memory" /usr/bin/sandbox-exec -p "$offline" \
    "$tool" long "$work/check" "$models" "$long" given 2>&1 | tee "$work/run"; then
  memory
else
  echo "NOT MEASURED: the long run failed or did not end within 60 minutes."
  code=1
fi

if [ "$code" -ne 0 ]; then
  echo "FAILED" >&2
  exit 1
fi
if [ -n "$without_apple" ]; then
  echo "PASSED, but not measured with Apple's recognition: its English speech files are missing on this Mac."
else
  echo "PASSED"
fi
