#!/bin/bash
# Why: who calls must be read from real programs and real events, and nobody may have to answer a question of macOS.
# What: script-gate-check.sh <source.tar> <sha256>. Builds gate-probe, a small program without a window, puts it into an app of
# its own with the dictionary of Trusty Voice, and tries the gate. It never starts Trusty Voice, opens no window, needs no
# permission and sends no event for which macOS would ask. Between two programs an event may therefore not be sent; the
# last line names what was not proven. Exit 0: all proven; 3: MEASURED, a point is not proven; 1: FAILED;
# 2: refused, nothing was tried. Only the answer -1744 counts as "macOS would ask"; another or a missing one is WRONG.
# `script-gate-check.sh --judge <said> <heard> <rule> <user>` only judges two saved logs of the last part,
# and `script-gate-check.sh --report <measured>` a saved log of the events inside one process.
# Network: swift fetches FluidAudio, WhisperKit and its swift-argument-parser from github.com, at the revisions in
# Package.swift. No model.
# Test: scripts/test-script-gate-check.sh
set -euo pipefail
umask 077
bad=0
check() {
  if [ "$2" = "$3" ]; then echo "ok: $1: $3"; else echo "WRONG: $1: ${3:-nothing}, wanted: $2"; bad=1; fi
}

# Whether the event with this label was sent. If macOS would ask, the point stays open.
open="" points=0
unproven() { echo "NOT PROVEN: $1: $2."; open="$open${open:+; }$1" points=$((points + 1)); }
sent() {
  answer=$(sed -n "s/^$1 \(answer .*\)/\1/p; s/^$1 \(not sent .*\)/\1/p; s/^$1 \(status .*\)/\1/p" "$said")
  case $answer in
    "answer "*) return 0 ;;
    "not sent -1744") unproven "$2" "macOS would ask" ;;
    *) echo "WRONG: $2: ${answer:-no answer}"; bad=1 ;;
  esac
  return 1
}

# judge <said> <heard> <rule of the sender> <user>. What the sender said, and what the listener heard.
judge() {
  local said=$1 heard=$2 rule=$3 user=$4 caller answer name got gone written
  if ! grep -qx listening "$heard"; then echo "FAILED: the listener did not start." >&2; return 1; fi
  caller=$(sed -n 's/^caller //p' "$said")
  [ -n "$caller" ] || { echo "WRONG: the sender did not start"; bad=1; }
  if sent Begn "the command from another program"; then check "the command from another program" "answer 10001" "$answer"; fi
  if sent odoc "the token of the sender in an event"; then
    check "an event without a question" "answer 10001" "$answer"
    check "its sender" "sender $caller source 3 user $user from $rule" "$(sed -n 's/^event odoc: //p' "$heard")"
  fi
  # The value of macOS must be there, or none at all, and then nobody is identified. That proves something only when the
  # false value was in the event before it was sent.
  for name in tokn esrc seid; do
    sent "$name" "a false $name" || continue
    got="$answer $(sed -n "s/^event $name: //p" "$heard")"
    case $name in
      tokn) gone="sender none source 3 user $user" ;;
      esrc) gone="sender $caller source none user $user" ;;
      seid) gone="sender $caller source 3 user none" ;;
    esac
    if [ "$got" = "answer 10003 $gone from nobody" ]; then echo "ok: a false $name does not arrive: $got"
    else check "a false $name is overwritten" "answer 10001 sender $caller source 3 user $user from $rule" "$got"; fi
    written=$(sed -n "s/^false $name //p" "$said")
    case $written in
      written) echo "ok: a false $name was in the event" ;;
      "refused "* | absent) unproven "a false $name" "it was not in the event, $written" ;;
      *) echo "WRONG: a false $name: no word whether it was written: ${written:-nothing}"; bad=1 ;;
    esac
  done
  return 0
}

# report <measured>. The answers to events inside one process, and who gave them: an error number does not say whose it is.
# app: the app as it is. broken: the same app without its dictionary; its gate must not count as closed, and no refusal may be
# missing. "zzzz" is an event that nobody knows, for comparison. All is measured at the end of the start, and again a second
# later while the main loop runs. Then, in the app, another handler takes get and set, and the next call must close the gate again.
order=(Begn getd setd Begn getd setd cnte crel delo move clon doex save clos zzzz name vers getd setd)
last=(getd setd Begn getd setd)
demand() {
  local line wanted note=""
  line=$(sed -n "s/^$1 $2 $3 //p" "$measured")
  case $1:$3:$2 in
    app:getd:39 | app:setd:40) wanted="status 0 error 1 value no ran stranger handler yes>yes" ;;
    *:zzzz:* | broken:Begn:*) wanted="status -1708 error 0 value no ran nobody handler no>no" ;;
    *:Begn:*) wanted="status 0 error 10003 value no ran TVBeginTranscription handler yes>yes" ;;
    *) wanted="status -1708 error 0 value no ran ours handler yes>yes" ;;
  esac
  # Seen once in each process: after the first refusal Cocoa hands the same event over again.
  if [ "$twice" -eq 0 ] && [ "$line" != "$wanted" ] && [ "$line" = "${wanted/ran ours/ran ours+ours}" ]; then
    note=" (our refusal ran twice)" line=$wanted twice=1
  fi
  check "$1, event $2, $3$note" "$wanted" "$line"
}
report() {
  local measured=$1 run number label twice labels
  for run in app broken; do
    check "$run, the watching works" "$run watch yes" "$(grep "^$run watch" "$measured" || true)"
    number=0 twice=0
    labels=("${order[@]}" "${order[@]}")
    if [ "$run" = app ]; then labels+=("${last[@]}"); fi
    for label in "${labels[@]}"; do
      number=$((number + 1))
      demand "$run" "$number" "$label"
    done
  done
  check "app, the gate is closed" "app closed yes" "$(grep '^app closed' "$measured" || true)"
  check "broken, the gate is not closed" "broken closed no" "$(grep '^broken closed' "$measured" || true)"
}

# The last line. "PASSED" only when nothing is open.
finish() {
  if [ "$bad" -ne 0 ]; then echo "FAILED" >&2; return 1; fi
  if [ "$points" -ne 0 ]; then echo "MEASURED, $points points not proven: $open"; return 3; fi
  echo "PASSED"
}
if [ "${1:-}" = --report ] && [ $# -eq 2 ]; then
  code=0
  report "$2"
  finish || code=$?
  exit "$code"
fi
if [ "${1:-}" = --judge ] && [ $# -eq 5 ]; then
  code=0
  judge "$2" "$3" "$4" "$5" && finish || code=$?
  exit "$code"
fi
[ $# -eq 2 ] || { echo "usage: $0 <source.tar> <sha256>" >&2; exit 64; }
fail() { echo "REFUSED: $1" >&2; exit 2; }
[ "$(shasum -a 256 "$1" | cut -d' ' -f1)" = "$2" ] || fail "the sum of the source does not match."
for name in xcodebuild swift-build swift-test; do
  if pgrep -x "$name" >/dev/null; then fail "$name is running."; fi
done
work=$(cd "$(mktemp -d "${TMPDIR:-/tmp}/trusty-voice-gate.XXXXXX")" && pwd -P)
started=()
# Only processes that this script started. The trap calls it.
# shellcheck disable=SC2329
clean() { for one in ${started[@]+"${started[@]}"}; do kill "$one" 2>/dev/null || true; done; rm -rf "${work:?}"; }
trap clean EXIT
tar -xf "$1" -C "$work"
cd "$work/assistants-app-native/TrustyVoiceMac"
if ! nice -n 15 swift build -j 2 --product gate-probe --cache-path "$work/cache" >"$work/log" 2>&1; then
  tail -n 40 "$work/log"
  echo "FAILED: the build." >&2
  exit 1
fi
program=$PWD/.build/debug/gate-probe

echo "== who a real program is"
"$program" wait & started+=($!); plain=$!
/usr/bin/osascript -e 'delay 300' & started+=($!); apple=$!
cp "$program" "$work/false-osascript"
codesign --force --sign - --identifier com.apple.osascript "$work/false-osascript" 2>/dev/null
"$work/false-osascript" wait & started+=($!); false=$!
sleep 2
hash_of() { codesign -dvvv "$1" 2>&1 | sed -n 's/^CDHash=//p'; }
check "osascript" 'anchor apple and identifier "com.apple.osascript"' "$("$program" identity "$apple")"
check "an ad hoc program" "cdhash H\"$(hash_of "$program")\"" "$("$program" identity "$plain")"
check "an ad hoc program that calls itself osascript" "cdhash H\"$(hash_of "$work/false-osascript")\"" "$("$program" identity "$false")"
check "a program that has ended" 'anchor apple and identifier "com.apple.sleep", then nobody' "$("$program" ended)"

echo "== the dictionary and the general events, sent inside one process"
app="$work/Gate Probe.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$program" "$app/Contents/MacOS/gate-probe"
cp Resources/TrustyVoice.sdef "$app/Contents/Resources/"
cat >"$app/Contents/Info.plist" <<'END'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>io.trusty.voice.mac.gate-probe</string>
<key>CFBundleExecutable</key><string>gate-probe</string>
<key>CFBundleName</key><string>Gate Probe</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
</dict></plist>
END
for key in NSAppleScriptEnabled OSAScriptingDefinition; do
  value=$(plutil -extract "$key" raw scripts/Info.plist)
  if [ "$value" = true ]; then plutil -insert "$key" -bool true "$app/Contents/Info.plist"
  else plutil -insert "$key" -string "$value" "$app/Contents/Info.plist"; fi
done
codesign --force --sign - "$app" 2>/dev/null
inside="$app/Contents/MacOS/gate-probe"
broken="$work/broken/Gate Probe.app"
mkdir "$work/broken"
cp -R "$app" "$broken"
rm "$broken/Contents/Resources/TrustyVoice.sdef"
codesign --force --sign - "$broken" 2>/dev/null
for run in app broken; do
  here=$inside
  if [ "$run" = broken ]; then here="$broken/Contents/MacOS/gate-probe"; fi
  "$here" measure "$run" >>"$work/measured" 2>"$work/noise" || { echo "WRONG: measure $run ended with $?"; bad=1; }
  tail -n 5 "$work/noise"
done
report "$work/measured"

echo "== an event from another program"
"$inside" listen >"$work/heard" 2>&1 & started+=($!); listener=$!
for _ in $(seq 1 50); do
  if grep -q listening "$work/heard"; then break; fi
  sleep 0.2
done
if ! grep -qx listening "$work/heard"; then
  cat "$work/heard"
  echo "FAILED: the listener did not start." >&2
  exit 1
fi
# It claims to be the real osascript.
"$work/false-osascript" call "$listener" "$apple" >"$work/said" || { echo "WRONG: the sender ended with $?"; bad=1; }
cat "$work/said" "$work/heard"
echo "NOT TRIED: osascript as the sender, a program with a developer signature, Trusty Voice itself."
code=0
judge "$work/said" "$work/heard" "cdhash H\"$(hash_of "$work/false-osascript")\"" "$(id -u)" && finish || code=$?
exit "$code"
