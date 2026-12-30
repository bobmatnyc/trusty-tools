#!/bin/bash
# Why: a wrong build in the folder for new builds would be offered to the user.
# What: runs publish-local.sh in a folder of its own with small false apps and a false codesign, which knows a team from
# the file Contents/team and a damaged app from Contents/broken. The sums, the copy and the rename are real.
# Test: this is the test of publish-local.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(cd "$(mktemp -d)" && pwd -P)
trap 'rm -rf "${work:?}"' EXIT
mkdir -p "$work/bin" "$work/mac/scripts"
cp scripts/publish-local.sh "$work/mac/scripts/"
cat >"$work/bin/codesign" <<'END'
#!/bin/bash
app=${*: -1}
team=$(cat "$app/Contents/team" 2>/dev/null)
if [ "$1" = -dvv ]; then echo "TeamIdentifier=${team:-not set}" >&2; exit 0; fi
[ ! -e "$app/Contents/broken" ] && [ -n "$team" ] && [[ "$*" == *" --deep --strict "*"= \"$team\""* ]]
END
chmod 755 "$work/bin/codesign"
export PATH="$work/bin:$PATH" TRUSTY_VOICE_INSTALLED="$work/installed.app" TRUSTY_VOICE_UPDATES="$work/support/Updates"
# app <place> <number> <team>
app() {
  mkdir -p "$1/Contents/MacOS"
  printf '<plist version="1.0"><dict><key>CFBundleVersion</key><string>%s</string></dict></plist>\n' "$2" >"$1/Contents/Info.plist"
  echo "program $2" >"$1/Contents/MacOS/TrustyVoiceMac"
  [ -z "$3" ] || printf '%s' "$3" >"$1/Contents/team"
}
sum() { shasum -a 256 "$work/mac/dist/$1/Trusty Voice.app/Contents/MacOS/TrustyVoiceMac" | cut -d' ' -f1; }
stage() { app "$work/mac/dist/$1/Trusty Voice.app" "$2" "$3"; }
app "$work/installed.app" 19 AAAAAAAAAA
stage good 20 AAAAAAAAAA
stage same 19 AAAAAAAAAA
stage old 9 AAAAAAAAAA
stage other 20 BBBBBBBBBB
stage adhoc 20 ''
stage broken 20 AAAAAAAAAA
touch "$work/mac/dist/broken/Trusty Voice.app/Contents/broken"
publish=$work/mac/scripts/publish-local.sh
bad=0
stops() {
  local name=$1 text=$2 out
  shift 2
  if out=$("$@" 2>&1); then echo "NOT NOTICED: $name"; bad=1
  elif [[ $out == *"$text"* ]]; then echo "ok: $name"
  else echo "OTHER ANSWER: $name: $out"; bad=1; fi
}
stops "without the word" usage "$publish" good "$(sum good)"
stops "another word" usage "$publish" good "$(sum good)" yes
stops "a stage with a path" usage "$publish" ../good "$(sum good)" released
stops "no such app" "there is no app" "$publish" none "$(sum good)" released
stops "another sum" "not the program" "$publish" good "$(sum old)" released
stops "the same number" "not newer" "$publish" same "$(sum same)" released
stops "an older number" "not newer" "$publish" old "$(sum old)" released
app "$work/blank.app" none AAAAAAAAAA
rm "$work/blank.app/Contents/Info.plist"
app "$work/word.app" word AAAAAAAAAA
stops "an installed app without a description" "number of the installed build" env TRUSTY_VOICE_INSTALLED="$work/blank.app" "$publish" good "$(sum good)" released
stops "an installed number that is a word" "number of the installed build" env TRUSTY_VOICE_INSTALLED="$work/word.app" "$publish" good "$(sum good)" released
stage noplist 20 AAAAAAAAAA
rm "$work/mac/dist/noplist/Trusty Voice.app/Contents/Info.plist"
stops "a new build without a description" "number of the new build" "$publish" noplist "$(sum noplist)" released
stops "another team" "another signer" "$publish" other "$(sum other)" released
stops "no team" "another signer" "$publish" adhoc "$(sum adhoc)" released
stops "a damaged app" "damaged" "$publish" broken "$(sum broken)" released
[ ! -e "$TRUSTY_VOICE_UPDATES" ] || { echo "NOT NOTICED: a refusal left something"; bad=1; }
"$publish" good "$(sum good)" released >"$work/said"
if diff -r "$work/mac/dist/good/Trusty Voice.app" "$TRUSTY_VOICE_UPDATES/build-20" && grep -q "^PUBLISHED .* build 20" "$work/said"; then
  echo "ok: published"
else echo "WRONG: published"; bad=1; fi
if grep -q AAAAAAAAAA "$work/said"; then echo "WRONG: the team was printed"; bad=1; fi
stops "a second time" "there already" "$publish" good "$(sum good)" released
[ "$(ls -A "$TRUSTY_VOICE_UPDATES")" = build-20 ] || { echo "WRONG: something else is in the folder"; bad=1; }
exit "$bad"
