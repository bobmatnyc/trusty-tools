#!/bin/bash
# Why: the app tells its user about each build in one folder, so only a released build may come there.
# What: publish-local.sh <stage> <sha256 of the signed program> released. Copies dist/<stage>/Trusty Voice.app to
# Updates/build-<number> in the support folder of the app, when the program has the sum that signing printed, the signature is whole, the
# team is that of the installed app and the number is higher. By hand, after the word that releases the build. It
# replaces nothing, installs nothing, and neither asks nor ends the running app. No team id is printed.
# Test: scripts/test-publish-local.sh
set -euo pipefail
fail() { echo "STOP: $1 Nothing was published." >&2; exit 1; }
if [ $# -ne 3 ] || [[ ! $1 =~ ^[a-z0-9][a-z0-9-]*$ ]] || [[ ! $2 =~ ^[0-9a-f]{64}$ ]] || [ "$3" != released ]; then
  echo "usage: $0 <stage> <sha256 of the signed program> released" >&2
  exit 64
fi
want=$2
app="$(cd "$(dirname "$0")/.." && pwd)/dist/$1/Trusty Voice.app"
installed=${TRUSTY_VOICE_INSTALLED:-$HOME/Applications/Trusty Voice.app}
updates=${TRUSTY_VOICE_UPDATES:-$HOME/Library/Application Support/io.trusty.voice.mac/Updates}
part=''
trap '[ -z "$part" ] || rm -rf "${part:?}"' EXIT

sum() { shasum -a 256 "$1" | cut -d' ' -f1; }
number() { plutil -extract CFBundleVersion raw "$1/Contents/Info.plist" 2>/dev/null; }
[ -d "$app" ] && [ ! -L "$app" ] || fail "there is no app at $app."
[ -d "$installed" ] || fail "there is no installed app to compare with."
team=$(codesign -dvv "$installed" 2>&1 | sed -n 's/^TeamIdentifier=//p') || true
[[ $team =~ ^[A-Z0-9]{10}$ ]] || fail "the installed app has no team."
rule="anchor apple generic and identifier \"io.trusty.voice.mac\" and certificate leaf[subject.OU] = \"$team\""
# sound <app>: ours, whole, and the program that was named.
sound() { codesign --verify --deep --strict -R="$rule" "$1" 2>/dev/null && [ "$(sum "$1/Contents/MacOS/TrustyVoiceMac")" = "$want" ]; }
sound "$app" || fail "the app is damaged, from another signer, or not the program with this sum."
new=$(number "$app") || new=''
old=$(number "$installed") || old=''
[[ $new =~ ^[1-9][0-9]*$ ]] || fail "the number of the new build cannot be read."
[[ $old =~ ^[1-9][0-9]*$ ]] || fail "the number of the installed build cannot be read."
[ "$new" -gt "$old" ] || fail "build $new is not newer than the installed build $old."
place="$updates/build-$new"
[ ! -e "$place" ] && [ ! -L "$place" ] || fail "$place is there already."

mkdir -p "$updates"
# The app looks only at names that begin with build-.
part=$(mktemp -d "$updates/.part-$new.XXXXXX")
ditto "$app" "$part/app"
sound "$part/app" || fail "the copy is not right."
# Unlike mv, this never puts the copy into a folder that came meanwhile.
/usr/bin/perl -e 'rename $ARGV[0], $ARGV[1] or exit 1' "$part/app" "$place" || fail "$place could not be made."
echo "PUBLISHED at $(date -u +%H:%M:%SZ): build $new, program $want"
echo "Place: $place"
echo "Installed is build $old; nothing was installed. The running app looks at its start, once an hour and at Check for Updates."
echo "To take it back: rm -r \"$place\""
