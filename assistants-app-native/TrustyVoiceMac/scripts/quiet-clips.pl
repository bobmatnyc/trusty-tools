#!/usr/bin/perl
# Why: the limits for quiet speech need clips with known words, and noise without any, at known levels.
# What: quiet-clips.pl <folder with clips.tsv and short-*.wav> <new folder> [only the first N]. Writes x.wav, 16 kHz mono, with its
# words in x.txt; an empty x.txt means that nobody speaks. A level is that of the loudest tenth of a second.
#   speech: 12 public clips at 5 levels: alone, and with room noise (pink) 20 and 12 dB below the loudest tenth; 4 of them also at 6 dB.
#   noise: white, pink, hum, fan and key clicks at 4 levels, for 5, 10 and 30 s, three times, each clip with its own fixed random start.
# 380 clips. The name begins with the place in the order: three rounds of 120, speech and noise in turn, then the 20 at 6 dB. So a
# run that is stopped has seen all kinds and levels of the rounds before. It reads and writes only these two folders.
# Test: scripts/test-quiet-clips.sh
use strict;
use warnings;

my ($from, $to, $only) = @ARGV;
die "usage: $0 <clips> <new folder> [only the first N]\n" unless @ARGV >= 2 && @ARGV <= 3 && ($only // 1) =~ /^[1-9]\d*$/;
mkdir $to or die "the folder must be new: $to\n";

my $rate = 16000;
my $tenth = $rate / 10;
my $tau = 6.283185307179586;

sub slurp { my ($name) = @_; open my $file, "<:raw", $name or die "$name: $!\n"; local $/; return scalar <$file> }

sub read_wave {
  my $wave = slurp($_[0]);
  my ($at, $format) = (12, "");
  while ($at + 8 <= length $wave) {
    my ($id, $size) = unpack "A4V", substr $wave, $at, 8;
    $format = join " ", unpack "vvV", substr $wave, $at + 8, 8 if $id eq "fmt";
    if ($id eq "data") {
      die "$_[0] is not 16 kHz mono\n" unless $format eq "1 1 $rate";
      return [unpack "s<*", substr $wave, $at + 8, $size];
    }
    $at += 8 + $size + $size % 2;
  }
  die "$_[0] has no sound\n";
}

# Only here the sound becomes whole numbers.
sub write_wave {
  my ($name, $sound) = @_;
  my $data = pack "s<*", map { my $v = sprintf "%.0f", $_ * 32768; $v > 32767 ? 32767 : $v < -32768 ? -32768 : $v } @$sound;
  open my $file, ">:raw", $name or die "$name: $!\n";
  print $file pack("A4VA4A4VvvVVvvA4V", "RIFF", 36 + length $data, "WAVE", "fmt ", 16, 1, 1, $rate, 2 * $rate, 2, 16, "data", length $data), $data;
  close $file or die "$name: $!\n";
}

sub loudest {
  my ($sound) = @_;
  my $loudest = 0;
  for (my $start = 0; $start < @$sound; $start += $tenth) {
    my $end = $start + $tenth - 1;
    $end = $#$sound if $end > $#$sound;
    my $sum = 0;
    $sum += $_ * $_ for @$sound[$start .. $end];
    my $level = sqrt($sum / ($end - $start + 1));
    $loudest = $level if $level > $loudest;
  }
  die "no sound\n" unless $loudest > 0;
  return $loudest;
}

sub at_level {
  my ($sound, $level) = @_;
  my $factor = $level / loudest($sound);
  return [map { $_ * $factor } @$sound];
}

# 1/f noise, with three filters by Paul Kellet.
sub pink {
  my ($count) = @_;
  my ($a, $b, $c) = (0, 0, 0);
  return [map {
    my $white = rand(2) - 1;
    $a = 0.99765 * $a + $white * 0.0990460;
    $b = 0.96300 * $b + $white * 0.2965164;
    $c = 0.57000 * $c + $white * 1.0526913;
    $a + $b + $c + $white * 0.1848;
  } 1 .. $count];
}

my %noise = (
  white => sub { [map { rand(2) - 1 } 1 .. $_[0]] },
  pink => \&pink,
  # The power line, 50 or 60 Hz, with its next tones and a little hiss.
  hum => sub {
    my $step = $tau * (rand() < 0.5 ? 50 : 60) / $rate;
    my @phase = map { rand $tau } 0 .. 3;
    return [map { sin($step * $_ + $phase[0]) + 0.5 * sin(2 * $step * $_ + $phase[1]) + 0.3 * sin(3 * $step * $_ + $phase[2])
      + 0.15 * sin(4 * $step * $_ + $phase[3]) + 0.05 * (rand(2) - 1) } 1 .. $_[0]];
  },
  # Air below about 500 Hz, the tone of the blades, and a slow change.
  fan => sub {
    my ($air, $tone, $slow, $phase) = (0, $tau * (90 + rand 60) / $rate, $tau * (0.2 + rand 0.6) / $rate, rand $tau);
    return [map { $air += 0.18 * (rand(2) - 1 - $air); ($air + 0.08 * sin($tone * $_)) * (1 + 0.25 * sin($slow * $_ + $phase)) } 1 .. $_[0]];
  },
  # Keys: 4 to 10 clicks a second, each some milliseconds long, in a very quiet room.
  keys => sub {
    my ($count) = @_;
    my $sound = pink($count);
    $_ *= 0.004 for @$sound;
    for (my $at = int rand 3200; $at < $count; $at += int(1600 + rand 2400)) {
      my ($force, $fade) = (0.4 + rand 0.6, 1 - 1 / (30 + rand 90));
      for my $i ($at .. $at + 799) { last if $i >= $count; $sound->[$i] += $force * (rand(2) - 1); $force *= $fade }
    }
    return $sound;
  },
);

my @levels = (0.012, 0.004, 0.018, 0.008);
my %words;
for (split /\n/, slurp("$from/clips.tsv")) {
  my ($name, undef, undef, $text) = split /\t/;
  $words{$name} = $text if defined $text;
}

my @plan;
for my $round (0 .. 2) {
  my (@speech, @noise);
  for my $level (@levels, 0.006) {
    for my $below (0, 20, 12) { push @speech, ["speech", $below, $level, $round * 4 + $_] for 1 .. 4 }
  }
  for my $seconds (10, 5, 30) {
    for my $level (@levels) { push @noise, ["noise", $_, $level, $seconds, $round + 1] for sort keys %noise }
  }
  while (@speech || @noise) { push @plan, grep { defined } shift @speech, shift @noise }
}
for my $level (@levels, 0.006) { push @plan, ["speech", 6, $level, $_] for 1 .. 4 }
$only = @plan if !defined $only || $only > @plan;

for my $number (1 .. $only) {
  my ($what, $kind, $level, @rest) = @{$plan[$number - 1]};
  # The same clip each time, whatever was made before it.
  srand 1000 + $number;
  my ($sound, $text, $name) = (undef, "");
  if ($what eq "speech") {
    my $clip = sprintf "short-%02d", $rest[0];
    $text = $words{$clip} // die "clips.tsv has no $clip\n";
    $sound = at_level(read_wave("$from/$clip.wav"), 1);
    if ($kind) {
      my $room = at_level(pink(scalar @$sound), 10 ** (-$kind / 20));
      $sound->[$_] += $room->[$_] for 0 .. $#$sound;
    }
    $name = sprintf "%03d_speech_%s_%.3f_%s", $number, $kind ? "room$kind" : "clean", $level, $clip;
  } else {
    $sound = $noise{$kind}->($rest[0] * $rate);
    $name = sprintf "%03d_noise_%s_%.3f_%ds-%d", $number, $kind, $level, @rest;
  }
  write_wave("$to/$name.wav", at_level($sound, $level));
  open my $file, ">", "$to/$name.txt" or die "$name: $!\n";
  print $file $text eq "" ? "" : "$text\n";
  close $file or die "$name: $!\n";
}
print "CLIPS made: $only of ", scalar @plan, "\n";
