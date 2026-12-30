#!/bin/bash
# Why: Parakeet and Whisper must be proven with their real models before the user gets them. Optional, and only on another Mac.
# What: remote-model-test.sh <source.tar> <sha256>. Builds engine-check, speaks five English texts into files
# (no loudspeaker, no microphone), two of them over 30 s, adds a quiet copy of the first, five seconds of silence and ten of noise, and runs it twice for each engine.
# Run 1 downloads the model, 464 MB or 629 MB from huggingface.co, checks all sums, loads it and recognizes the clips.
# Run 2 is a new process without any network. Silence and noise must give no text. Prints all times, both times of
# prepare() with the model of the Mac, and sizes, and deletes what it made. Network: github.com for the packages, huggingface.co and *.hf.co for the models.
# Test: exit 0 only when all four runs end with ENGINE CHECK PASSED. A failed engine does not stop the other one.
#
# remote-model-test.sh measure <source.tar> <sha256> <data folder> <packages folder> <minutes> [only the first N clips]
# measures quiet speech and noise with Whisper instead, without any network, and ends itself before the minutes (30 to 60) are over.
# The data folder has clips/ (public LibriSpeech clips with clips.tsv) and models/Whisper; it is only read. The packages folder has
# bare git copies of FluidAudio, argmax-oss-swift and swift-argument-parser, and the binary file of FluidAudio under SwiftPM's name.
# scripts/quiet-clips.pl makes the clips. Prints a line for each clip and tables of them, also for a run that ran out of time.
# Exit 0: every clip was measured; 4: not all of them. No number is a failure, because the limits are chosen from them.
set -euo pipefail
umask 077
fail() { echo "REFUSED: $1" >&2; exit 2; }
begin=$(date +%s)
measuring='' data='' packages='' minutes=0 only=''
if [ "${1:-}" = measure ] && { [ $# -eq 6 ] || [ $# -eq 7 ]; }; then
  measuring=yes data=$4 packages=$5 minutes=$6 only=${7:-}
  set -- "$2" "$3"
  [[ $minutes =~ ^[1-9][0-9]$ ]] && [ "$minutes" -ge 30 ] && [ "$minutes" -le 60 ] || fail "the minutes must be 30 to 60."
  [ -f "$data/clips/clips.tsv" ] && [ -d "$data/models/Whisper" ] || fail "the data folder has no clips or no Whisper."
  data=$(cd "$data" && pwd) packages=$(cd "$packages" && pwd) || fail "the packages folder is missing."
fi
[ $# -eq 2 ] || { echo "usage: $0 [measure] <source.tar> <sha256> [<data> <packages> <minutes> [clips]]" >&2; exit 64; }

echo "macOS $(sw_vers -productVersion), $(sysctl -n machdep.cpu.brand_string), $(($(sysctl -n hw.memsize) >> 30)) GB"
[ "$(uname -m)" = arm64 ] || fail "the test needs Apple silicon."
[ "$(sw_vers -productVersion | cut -d. -f1)" -ge 26 ] || fail "the app needs macOS 26."
for name in xcodebuild swift-build swift-test engine-check; do
  if pgrep -x "$name" >/dev/null; then fail "$name is running."; fi
done
[ "$(shasum -a 256 "$1" | cut -d' ' -f1)" = "$2" ] || fail "the sum of the source does not match."
[ "$(df -g "${TMPDIR:-/tmp}" | awk 'NR == 2 { print $4 }')" -ge 12 ] || fail "12 GB must be free."
if [ -z "$measuring" ]; then
  voices=$(say -v '?')
  grep -q '^Samantha .*en_US' <<<"$voices" || fail "the English voice Samantha is missing."
fi
# Core ML keeps its prepared model here, under the name of the program. A new name each time, also in the signature, so
# that the first prepare() is that of a program which never loaded the model.
name="engine-check-$(date +%s)"
cache="$HOME/Library/Caches/$name"
[ ! -e "$cache" ] || fail "$cache is there already; this test deletes only what it made."

work=$(mktemp -d "${TMPDIR:-/tmp}/trusty-voice-model.XXXXXX")
clips=''
trap '[ -z "$clips" ] || { kill "$clips"; wait "$clips"; } 2>/dev/null; rm -rf "$work" "$cache"' EXIT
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

build=(swift build -c release --product engine-check --cache-path "$work/cache")
build_limit=2700
if [ -n "$measuring" ]; then
  # Git may only open files, so a package that is not there stops the build and is not downloaded.
  export GIT_ALLOW_PROTOCOL=file
  count=0
  # local_package <address> <copy> <revision>
  local_package() {
    [ -z "$3" ] || grep -q "\"$3\"" Package.swift || fail "Package.swift has another revision of $2."
    git --git-dir="$packages/$2" cat-file -e "${3:-HEAD}^{commit}" 2>/dev/null || fail "no usable copy of $2."
    export "GIT_CONFIG_KEY_$count=url.file://$packages/$2.insteadOf" "GIT_CONFIG_VALUE_$count=$1"
    count=$((count + 1))
    export GIT_CONFIG_COUNT=$count
  }
  local_package https://github.com/FluidInference/FluidAudio FluidAudio 7e73ea3099706a21cf06e478c4440d1e9cdd0830
  local_package https://github.com/argmaxinc/argmax-oss-swift argmax-oss-swift a2e6e622cb6d26dda8df9f3182bd72575432e655
  local_package https://github.com/apple/swift-argument-parser.git swift-argument-parser ""
  mkdir -p "$work/cache/artifacts" "$work/home"
  cp "$packages"/https___github_com_FluidInference_text_processing_rs_*_zip "$work/cache/artifacts/" || fail "no binary file of FluidAudio."
  # Nothing of the build goes to the home folder.
  build=(env HOME="$work/home" CFFIXED_USER_HOME="$work/home" "${build[@]}" -j 6 --config-path "$work/config"
    --security-path "$work/security" --disable-keychain)
  # At least 15 minutes stay for the clips.
  build_limit=$((minutes * 60 - 900))
  # While the program is built. The model is a copy, because the store of the app may delete files next to it.
  nice -n 15 /usr/bin/perl scripts/quiet-clips.pl "$data/clips" "$work/samples" ${only:+"$only"} >"$work/clips-log" 2>&1 &
  clips=$!
  mkdir "$work/models"
  cp -RP "$data/models/Whisper" "$work/models/"
else
  build+=(-j 2)
fi
started=$(date +%s)
if ! limited "$build_limit" nice -n 15 "${build[@]}" >"$work/log" 2>&1; then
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

# tables <file>: counts the lines of engine-check. Of a noise clip any text is invented; `insert` is what the rule would do.
tables() {
  /usr/bin/awk -F '\t' '
    function range(who, i, value) {
      value = $i
      if (value == "-") { missing[who, i]++; return }
      if (!((who, i) in low) || value + 0 < low[who, i]) low[who, i] = value + 0
      if (!((who, i) in high) || value + 0 > high[who, i]) high[who, i] = value + 0
    }
    $1 != "CLIP" || $2 == "name" { next }
    {
      split($2, part, "_")
      group = part[2] " " part[3] " " part[4]
      if (!(group in clips)) order[++groups] = group
      clips[group]++; seconds += $3; all++
      if ($3 + 0 > slowest) slowest = $3 + 0
      words[group, $13]++
      if ($11 == "insert") insert[group, $13]++
      else if ($11 != "none") held[$13 " " $11]++
      if (part[2] == "noise") { noise++; if ($13 == "INVENTED") { invented++; if ($11 == "insert") letIn++ } }
      who = part[2] " " $13
      seen[who]++
      for (i = 4; i <= 10; i++) range(who, i, $i)
    }
    END {
      if (!all) { print "NO CLIP was measured."; exit }
      print "TABLE group: clips | right, of them the rule inserts | wrong, inserts | empty or nothing | invented, inserts | failed"
      for (g = 1; g <= groups; g++) {
        group = order[g]
        printf "%-22s %3d | %3d %3d | %3d %3d | %3d | %3d %3d | %d\n", group, clips[group], words[group, "RIGHT"], insert[group, "RIGHT"],
          words[group, "WRONG"], insert[group, "WRONG"], words[group, "EMPTY"] + words[group, "NOTHING"],
          words[group, "INVENTED"], insert[group, "INVENTED"], words[group, "FAILED"]
      }
      print "WHY the rule holds a text:"
      for (why in held) print "  " why ": " held[why]
      print "RANGES, lowest to highest (missing):"
      split("- - - loudest background rise no-speech mean-log compression temperature", title, " ")
      for (who in seen) {
        line = "  " who " (" seen[who] "):"
        for (i = 4; i <= 10; i++) line = line " " title[i] " " (((who, i) in low) ? low[who, i] " to " high[who, i] : "-") " (" missing[who, i] + 0 ")"
        print line
      }
      printf "TIME for a clip: %.2f s on average, %.2f s at most\n", seconds / all, slowest
      printf "NOISE: %d clips, INVENTED %d, of them LET IN by the rule %d\n", noise, invented, letIn
      if (noise && !letIn) printf "None in %d clips proves only a rate below about %.1f %%, and only for these kinds of noise.\n", noise, 300 / noise
    }' "$1"
}

if [ -n "$measuring" ]; then
  wait "$clips" || { cat "$work/clips-log" >&2; echo "FAILED: the clips." >&2; exit 1; }
  clips=''
  cat "$work/clips-log"
  echo "MISSING: breathing, cough and distant speech. There is no free source of them in the data folder."
  left=$((begin + minutes * 60 - 45 - $(date +%s)))
  [ "$left" -ge 60 ] || { echo "FAILED: no time is left for the clips." >&2; exit 4; }
  echo "MEASURE: $left s for loading and all clips"
  code=0
  limited "$left" /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network-outbound (remote ip))' \
    nice -n 5 "$tool" whisper "$work/models" "$work/samples" measure 2>&1 | tee "$work/measured" || code=1
  tables "$work/measured"
  made=$(find "$work/samples" -name '*.wav' | wc -l | tr -d ' ')
  measured=$(awk -F '\t' '$1 == "CLIP" && $2 != "name" && $13 != "FAILED"' "$work/measured" | wc -l | tr -d ' ')
  echo "MEASURED: $measured of $made clips, $((($(date +%s) - begin) / 60)) minutes in all"
  [ "$code" -eq 0 ] && [ "$measured" -eq "$made" ] || { echo "INCOMPLETE" >&2; exit 4; }
  echo "COMPLETE"
  exit 0
fi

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
