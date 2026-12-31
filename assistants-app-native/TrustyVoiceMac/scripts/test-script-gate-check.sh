#!/bin/bash
# Why: the check of the gate must not pass when something is missing or wrong.
# What: gives script-gate-check.sh saved logs, good and bad, and compares its last line and exit code. Starts no program.
# Test: this is one.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/trusty-voice-gate-test.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
bad=0
rule='cdhash H"aa"'
true_one="sender 9 source 3 user 501 from $rule"
good() {
  printf '%s\n' "caller 9" "Begn answer 10001" "odoc answer 10001" "false tokn written" "tokn answer 10001" \
    "false esrc written" "esrc answer 10001" "false seid written" "seid answer 10001" >"$work/said"
  printf '%s\n' listening "event odoc: $true_one" "event tokn: $true_one" "event esrc: $true_one" "event seid: $true_one" >"$work/heard"
}
# change <file> <sed command>
change() { sed "$2" "$work/$1" >"$work/new"; mv "$work/new" "$work/$1"; }
expect() {
  local code=0 last
  last=$("$here/script-gate-check.sh" --judge "$work/said" "$work/heard" "$rule" 501 2>&1 | tail -1; exit "${PIPESTATUS[0]}") || code=$?
  if [ "$code" -eq "$2" ] && [ "$last" = "$3" ]; then echo "ok: $1"; else echo "WRONG: $1: $code, $last"; bad=1; fi
  good
}
good
expect "all proven" 0 PASSED
change said 's/^Begn .*/Begn not sent -1744/'
expect "macOS would ask for the command" 3 "MEASURED, 1 points not proven: the command from another program"
change said 's/^\([Bo][a-z]*\) answer.*/\1 not sent -1744/; s/^\([tes][a-z]*\) answer.*/\1 not sent -1744/'
expect "macOS would ask for all" 3 "MEASURED, 5 points not proven: the command from another program; the token of the sender in an event; a false tokn; a false esrc; a false seid"
change heard '/listening/d'
expect "no listener" 1 "FAILED: the listener did not start."
for name in Begn odoc tokn esrc seid; do
  for error in -600 -1743 -1712 -17440; do
    change said "s/^$name .*/$name not sent $error/"
    expect "$name not sent $error" 1 FAILED
  done
  change said "/^$name /d"
  expect "$name without an answer" 1 FAILED
  change said "s/^$name .*/$name answer 0/"
  expect "$name with an empty answer" 1 FAILED
done
for name in tokn esrc seid; do
  change said "/^false $name /d"
  expect "$name without a word about writing" 1 FAILED
  change said "s/^false $name .*/false $name refused -10000/"
  expect "$name refused at writing" 3 "MEASURED, 1 points not proven: a false $name"
  change said "s/^false $name .*/false $name absent/"
  expect "$name absent after writing" 3 "MEASURED, 1 points not proven: a false $name"
done
change said 's/^Begn .*/Begn status -1708/'
expect "sent, but -1708" 1 FAILED
: >"$work/said"
expect "no sender" 1 FAILED
change said 's/^Begn .*/Begn not sent -1744/; s/^odoc .*/odoc not sent -600/'
expect "one open and one wrong" 1 FAILED
change heard 's/^event tokn: .*/event tokn: sender 7 source 3 user 501 from anchor apple and identifier "com.apple.osascript"/'
expect "a false token is believed" 1 FAILED
change heard 's/^event esrc: .*/event esrc: sender 9 source 1 user 501 from nobody/'; change said 's/^esrc .*/esrc answer 10003/'
expect "a false source arrives" 1 FAILED
change heard 's/^event seid: .*/event seid: sender 9 source 3 user 0 from nobody/'; change said 's/^seid .*/seid answer 10003/'
expect "a false user arrives" 1 FAILED
change heard 's/^event tokn: .*/event tokn: sender none source 3 user 501 from nobody/'; change said 's/^tokn .*/tokn answer 10003/'
expect "a false token is taken away" 0 PASSED
change heard '/^event seid/d'
expect "an event that nobody heard" 1 FAILED

# The events inside one process: only the good answers from the right handler pass.
order=(Begn getd setd Begn getd setd cnte crel delo move clon doex save clos zzzz name vers getd setd)
whole() {
  local run number label labels
  for run in app broken; do
    echo "$run watch yes"
    number=0
    labels=("${order[@]}" "${order[@]}")
    if [ "$run" = app ]; then labels+=(getd setd Begn getd setd); fi
    for label in "${labels[@]}"; do
      number=$((number + 1))
      case $run:$label:$number in
        app:getd:39 | app:setd:40) echo "$run $number $label status 0 error 1 value no ran stranger handler yes>yes" ;;
        *:zzzz:* | broken:Begn:*) echo "$run $number $label status -1708 error 0 value no ran nobody handler no>no" ;;
        *:Begn:*) echo "$run $number $label status 0 error 10003 value no ran TVBeginTranscription handler yes>yes" ;;
        *) echo "$run $number $label status -1708 error 0 value no ran ours handler yes>yes" ;;
      esac
    done
  done >"$work/measured"
  printf '%s\n' "app closed yes" "broken closed no" >>"$work/measured"
}
told() {
  local code=0 text
  text=$("$here/script-gate-check.sh" --report "$work/measured" 2>&1) || code=$?
  if [ "$code" -eq "$2" ] && [ "$(printf '%s\n' "$text" | tail -1)" = "$3" ] && [[ $text == *"$4"* ]]; then echo "ok: $1"
  else echo "WRONG: $1: $code"; printf '%s\n' "$text"; bad=1; fi
  whole
}
whole
told "all as wanted" 0 PASSED "ok: app, event 1, Begn"
change measured 's/^\(app 2 getd .*\) ran ours /\1 ran ours+ours /'
told "the refusal ran twice" 0 PASSED "ok: app, event 2, getd (our refusal ran twice)"
change measured 's/^\([a-z]* 2 getd .*\) ran ours /\1 ran ours+ours /'
told "twice, once in each process" 0 PASSED "ok: broken, event 2, getd (our refusal ran twice)"
change measured 's/^\(app [23] [gs]etd .*\) ran ours /\1 ran ours+ours /'
told "twice for two events" 1 FAILED "WRONG: app, event 3, setd"
change measured 's/^\(app 21 getd .*\) ran ours /\1 ran nobody /'
told "replaced a second later" 1 FAILED "WRONG: app, event 21, getd"
change measured 's/^\(app 42 getd .*\) ran .*/\1 ran stranger handler yes>yes/; s/^app 42 getd status -1708 error 0/app 42 getd status 0 error 1/'
told "a call does not close the gate again" 1 FAILED "WRONG: app, event 42, getd"
change measured 's/^app 39 getd .*/app 39 getd status -1708 error 0 value no ran ours handler yes>yes/'
told "the other handler was never there" 1 FAILED "WRONG: app, event 39, getd"
change measured 's/^app 1 Begn .*/app 1 Begn status -1708 error 0 value no ran nobody handler no>no/'
told "the first command finds no handler" 1 FAILED "WRONG: app, event 1, Begn"
change measured 's/^app 2 getd .*/app 2 getd status 0 error -1700 value no ran ours handler yes>yes/'
told "Cocoa answers after our refusal" 1 FAILED "WRONG: app, event 2, getd"
for name in getd setd cnte crel delo move clon doex save clos name vers; do
  for run in app broken; do
    change measured "s/^\($run [0-9]* $name .*\) ran ours /\1 ran nobody /"
    told "$run, $name: -1708, but not from us" 1 FAILED "WRONG: $run, event"
  done
done
change measured 's/^\(app 18 getd .*\) ran ours /\1 ran nobody /'
told "replaced at the end" 1 FAILED "WRONG: app, event 18, getd"
change measured 's/^\(app 3 setd .*\) ran ours /\1 ran ours+NSSetCommand /'
told "a command of Cocoa ran too" 1 FAILED "WRONG: app, event 3, setd"
change measured 's/^\(app 16 name .*\) value no /\1 value yes /'
told "a value came" 1 FAILED "WRONG: app, event 16, name"
change measured '/^broken 18 /d'
told "an event is missing" 1 FAILED "WRONG: broken, event 18, getd: nothing"
change measured 's/^app watch yes/app watch no/'
told "the watching does not work" 1 FAILED "WRONG: app, the watching"
change measured 's/^app closed yes/app closed no/'
told "the gate is not closed" 1 FAILED "WRONG: app, the gate"
change measured 's/^broken closed no/broken closed yes/'
told "closed without a dictionary" 1 FAILED "WRONG: broken, the gate"
: >"$work/measured"
told "nothing measured" 1 FAILED "WRONG: app, event 1, Begn: nothing"
if [ "$bad" -ne 0 ]; then echo "FAILED" >&2; exit 1; fi
echo "PASSED"
