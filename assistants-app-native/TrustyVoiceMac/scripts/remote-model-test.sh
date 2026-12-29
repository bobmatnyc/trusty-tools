#!/bin/bash
# Why: Parakeet and Whisper must be proven with their real models before the user gets them. Optional, and only on another Mac.
# What: remote-model-test.sh <source.tar> <sha256>. Builds engine-check, speaks five English texts into files
# (no loudspeaker, no microphone), two of them over 30 s, adds a quiet copy of the first, five seconds of silence and ten of noise, and runs it twice for each engine.
# Run 1 downloads the model, 464 MB or 629 MB from huggingface.co, checks all sums, loads it and recognizes the clips.
# Run 2 is a new process without any network. Silence and noise must give no text. Prints all times, both times of
# prepare() with the model of the Mac, and sizes, and deletes what it made. Network: github.com for the packages, huggingface.co and *.hf.co for the models.
# Test: exit 0 only when all four runs end with ENGINE CHECK PASSED. A failed engine does not stop the other one.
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
[ "$(df -g "${TMPDIR:-/tmp}" | awk 'NR == 2 { print $4 }')" -ge 12 ] || fail "12 GB must be free."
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
echo "TIME release build with FluidAudio and WhisperKit: $(($(date +%s) - started)) s"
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

# sound <name> <seconds> <loudest value>: random samples, the same each time, and no words. 0 is silence.
sound() {
  : >"$work/samples/$1.txt"
  /usr/bin/perl -e '
    my ($seconds, $loudest) = @ARGV;
    srand 1;
    my $data = pack "s<*", map { int((rand(2) - 1) * $loudest) } 1 .. $seconds * 16000;
    print pack("A4VA4A4VvvVVvvA4V", "RIFF", 36 + length $data, "WAVE", "fmt ", 16, 1, 1, 16000, 32000, 2, 16,
      "data", length $data), $data;
  ' "$2" "$3" >"$work/samples/$1.wav"
  echo "SAMPLE $1: $2 s, no words"
}
sound d-silence 5 0
# Louder than the limit under which Whisper is not asked at all, so the model itself must stay silent.
sound e-noise 10 3000

# The first sample again, so quiet that its loudest tenth of a second is 0.012. The app must keep its words.
cp "$work/samples/a-short.txt" "$work/samples/f-quiet.txt"
/usr/bin/perl -0777 -ne '
  my $at = 12;
  $at += 8 + unpack("V", substr($_, $at + 4, 4)) while $at < length($_) && substr($_, $at, 4) ne "data";
  my @data = unpack "s<*", substr($_, $at + 8, unpack("V", substr($_, $at + 4, 4)));
  my $loudest = 0;
  for (my $from = 0; $from < @data; $from += 1600) {
    my $to = $from + 1599 < $#data ? $from + 1599 : $#data;
    my $sum = 0;
    $sum += $_ * $_ for @data[$from .. $to];
    my $level = sqrt($sum / ($to - $from + 1));
    $loudest = $level if $level > $loudest;
  }
  die "no sound" unless $loudest > 0;
  my $new = pack "s<*", map { sprintf "%.0f", $_ * 0.012 * 32768 / $loudest } @data;
  print pack("A4VA4A4VvvVVvvA4V", "RIFF", 36 + length $new, "WAVE", "fmt ", 16, 1, 1, 16000, 32000, 2, 16,
    "data", length $new), $new;
' "$work/samples/a-short.wav" >"$work/samples/f-quiet.wav"
echo "SAMPLE f-quiet: like a-short, loudest tenth of a second 0.012"

# About 45 s with two pauses. The second one ends at 29 s, so that the next sentence runs over the end of the 30 s
# that Whisper takes at once.
speak g1 "On Monday we clean the kitchen and wash the windows. On Tuesday we buy bread, milk and apples for the whole family. Then we carry the old chairs down to the street, where a neighbor picks them up."
speak g2 "On Wednesday my sister comes by train, and we meet her at the station. In the evening we cook a large soup and sit in the garden until it gets dark."
speak g3 "But please do not come on Friday, because the house is closed and nobody will open the door. On Saturday we drive to the lake and swim. On Sunday we rest, read the paper and write a long letter to our old friends in the north. They live near the sea, and they always send us pictures of their boat."
cat "$work/samples/g1.txt" "$work/samples/g2.txt" "$work/samples/g3.txt" >"$work/samples/g-pauses.txt"
/usr/bin/perl -e '
  my $new = "";
  while (my ($second, $name) = splice @ARGV, 0, 2) {
    open(my $file, "<", $name) or die $name;
    local $/;
    my $wave = <$file>;
    my $at = 12;
    $at += 8 + unpack("V", substr($wave, $at + 4, 4)) while $at < length($wave) && substr($wave, $at, 4) ne "data";
    my $silence = $second * 32000 - length $new;
    die "no pause before $name" if $silence < 32000;
    $new .= "\0" x $silence . substr($wave, $at + 8, unpack("V", substr($wave, $at + 4, 4)));
  }
  print pack("A4VA4A4VvvVVvvA4V", "RIFF", 36 + length $new, "WAVE", "fmt ", 16, 1, 1, 16000, 32000, 2, 16,
    "data", length $new), $new;
' 1 "$work/samples/g1.wav" 18 "$work/samples/g2.wav" 29 "$work/samples/g3.wav" >"$work/samples/g-pauses.wav"
rm "$work/samples"/g[123].wav "$work/samples"/g[123].txt
echo "SAMPLE g-pauses: $(afinfo "$work/samples/g-pauses.wav" | awk '/estimated duration/ { print $3 }') s, speech from 1, 18 and 29 s"

# Over a minute without a long pause: the edges must lie in the short ones between the sentences.
speak h-pauses "Last summer we walked along the river for a whole week. The weather was warm, and every evening we cooked a simple meal near the water. My brother carried the tent, and I carried the food. On the third day we met an old farmer who showed us a shorter way through the hills. He told us many stories about his village, about the hard winter when the road was closed, and about the children who built a boat from an old door. When we came home, we were tired but very happy, and we decided to go again next year. The meeting starts after lunch. We will talk about the new garden, the old bridge and the train to the city. Bring your notes and a warm coat. On Monday we clean the kitchen and wash the windows. On Tuesday we buy bread, milk and apples for the whole family. Then we carry the old chairs down to the street, where a neighbor picks them up. On Wednesday my sister comes by train, and we meet her at the station. In the evening we cook a large soup and sit in the garden until it gets dark. But please do not come on Friday, because the house is closed and nobody will open the door. On Saturday we drive to the lake and swim. On Sunday we rest, read the paper and write a long letter to our old friends in the north. They live near the sea, and they always send us pictures of their boat."

# prepared <run> <text>: the time of prepare(), with the checksums of all files in it.
prepared() {
  local seconds
  seconds=$(sed -nE 's/^TIME prepare, checksums and load: (.*)$/\1/p' "$work/$1" 2>/dev/null || true)
  echo "PREPARE $2: ${seconds:-no value} ($(sysctl -n hw.model), macOS $(sw_vers -productVersion))"
}
models="$work/models"
code=0
for engine in parakeet whisper; do
  echo "RUN 1 $engine: download, first load, clips"
  limited 3600 "$tool" "$engine" "$models" "$work/samples" download 2>&1 | tee "$work/$engine-run1" || code=1
  [ -d "$models" ] || continue
  echo "SIZE of the model: $(du -sk "$models" | cut -f1) kB; prepared by Core ML, all engines so far: $(du -sk "$cache" 2>/dev/null | cut -f1 || true) kB"
  echo "RUN 2 $engine: new process, no network, clips, removal"
  limited 1200 /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network-outbound (remote ip))' \
    "$tool" "$engine" "$models" "$work/samples" remove 2>&1 | tee "$work/$engine-run2" || code=1
  prepared "$engine-run1" "$engine, first time in this program"
  prepared "$engine-run2" "$engine, again, in a new process of this program"
done
echo "A first value can still be too small: macOS has a cache of its own for the Neural Engine, and whether it knows"
echo "a model from another program on this Mac cannot be seen from here."
if [ "$code" -ne 0 ]; then
  echo "FAILED" >&2
  exit 1
fi
echo "PASSED"
