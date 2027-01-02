#!/bin/bash
# Why: a clip at a wrong level, or another one each time, would make the measurement worthless.
# What: makes the first ten clips of quiet-clips.pl from invented sounds of one second, twice, and checks names, texts, levels and
# that both times are the same. No model, no compiler, no network.
# Test: this is the test; exit 0 when everything is right.
set -euo pipefail
cd "$(dirname "$0")"
work=$(mktemp -d "${TMPDIR:-/tmp}/trusty-voice-clips.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir "$work/from"
for number in 01 02 03 04 05 06 07 08 09 10 11 12; do
  printf 'short-%s\tshort\t1.00\tword %s\n' "$number" "$number" >>"$work/from/clips.tsv"
  /usr/bin/perl -e '
    my $data = pack "s<*", map { 9000 * sin($_ / 9) * ($_ % 3200 < 1600 ? 1 : 0.02) } 1 .. 16000;
    print pack("A4VA4A4VvvVVvvA4V", "RIFF", 36 + length $data, "WAVE", "fmt ", 16, 1, 1, 16000, 32000, 2, 16, "data", length $data), $data;
  ' >"$work/from/short-$number.wav"
done
[ "$(./quiet-clips.pl "$work/from" "$work/one" 10)" = "CLIPS made: 10 of 380" ]
./quiet-clips.pl "$work/from" "$work/two" 10 >/dev/null
diff -r "$work/one" "$work/two"
if ./quiet-clips.pl "$work/from" "$work/one" 1 2>/dev/null; then echo "FAILED: it wrote into an old folder" >&2; exit 1; fi
[ "$(find "$work/one" -name '*_noise_*.wav' | wc -l)" -eq 5 ]
for wave in "$work"/one/*.wav; do
  text=$(cat "${wave%.wav}.txt")
  case $wave in
    *_speech_*) [ "$text" = "word ${wave: -6:2}" ] ;;
    *) [ -z "$text" ] ;;
  esac || { echo "FAILED: the text of $wave" >&2; exit 1; }
  /usr/bin/perl -0777 -ne '
    my @data = unpack "s<*", substr $_, 44;
    my ($wanted) = $ARGV =~ /_(0\.\d+)_/;
    my $loudest = 0;
    while (my @piece = splice @data, 0, 1600) {
      my $sum = 0;
      $sum += ($_ / 32768) ** 2 for @piece;
      my $level = sqrt($sum / @piece);
      $loudest = $level if $level > $loudest;
    }
    die sprintf "FAILED: %s has the level %.5f\n", $ARGV, $loudest if abs($loudest - $wanted) > 0.01 * $wanted;
  ' "$wave"
done
echo "PASSED"
