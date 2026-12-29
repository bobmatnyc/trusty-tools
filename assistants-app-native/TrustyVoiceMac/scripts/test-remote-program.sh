#!/bin/bash
# Why: a program from another Mac must be the one of this commit, or the build must stop.
# What: runs remote-program.sh and build.sh in a small git checkout with false commands for swift, codesign and
# security. Nothing is compiled or signed; the sums, the icon check and git are the real ones.
# Test: this is the test of remote-program.sh and of build.sh with a ready program.
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(cd "$(mktemp -d)" && pwd -P)
trap 'rm -rf "${work:?}"' EXIT
mac=$work/repo/assistants-app-native/TrustyVoiceMac
mkdir -p "$work/bin" "$mac" "$mac/../TrustyVoice/scripts" "$mac/../TrustyVoice/Sources" "$mac/../TrustyVoice/SpeakerModels" "$mac/../TrustyVoiceKit" "$mac/../TrustyVoiceParakeet/Licenses"
cp -R scripts Resources Licenses "$mac/"
cp ../TrustyVoiceParakeet/Licenses/Parakeet-CREDITS.txt "$mac/../TrustyVoiceParakeet/Licenses/"
cp -R ../TrustyVoice/Licenses "$mac/../TrustyVoice/Licenses"
cp ../TrustyVoice/scripts/speaker_models.sh "$mac/../TrustyVoice/scripts/"
cp ../TrustyVoiceKit/LICENSE-muesli-ios "$mac/../TrustyVoiceKit/"
echo code >"$mac/../TrustyVoice/Sources/a.swift"
echo model >"$mac/../TrustyVoice/SpeakerModels/model"
(cd "$mac/../TrustyVoice/SpeakerModels" && shasum -a 256 model >../SpeakerModels.sha256)
printf 'dist\n.staging.*\nSpeakerModels/\n' >"$work/repo/.gitignore"
cat >"$work/bin/swift" <<'END'
#!/bin/bash
echo "$*" >>"$CALLS"
[ "${BROKEN:-}" != yes ] || { echo "error: broken"; exit 1; }
mkdir -p .build/release
cp /usr/bin/true .build/release/TrustyVoiceMac
END
# NO_KEY: signing with a key fails; ad hoc works. The variables are for the false commands, not for here.
# shellcheck disable=SC2016
printf '#!/bin/bash\n[ "${NO_KEY:-}" != yes ] || [ "$2 $3" != "--sign ABC" ]\n' >"$work/bin/codesign"
printf '#!/bin/bash\nexit 1\n' >"$work/bin/pgrep"
# shellcheck disable=SC2016
printf '#!/bin/bash\n[ -z "${IDENTITY:-}" ] || echo "  1) $IDENTITY \\"Apple Development: test\\""\n' >"$work/bin/security"
printf '#!/bin/bash\necho Xcode\n' >"$work/bin/xcodebuild"
chmod 755 "$work"/bin/*
export PATH="$work/bin:$PATH" CALLS="$work/calls"
: >"$CALLS"
git_here() { git -C "$work/repo" -c user.name=test -c user.email=test@example.com -c commit.gpgsign=false -c core.hooksPath=/dev/null "$@"; }
git_here init -q
git_here add .
git_here commit -q -m one
git_here archive -o "$work/source.tar" HEAD
sum() { shasum -a 256 "$1" | cut -d' ' -f1; }
source=$(sum "$work/source.tar")
bad=0
# Runs a command that must stop with this text and leave the finished app as it was.
stops() {
  local name=$1 text=$2 out
  shift 2
  if out=$("$@" 2>&1); then echo "NOT NOTICED: $name"; bad=1
  elif [[ $out == *"$text"* ]]; then echo "ok: $name"
  else echo "OTHER ANSWER: $name: $out"; bad=1; fi
}
remote=$mac/scripts/remote-program.sh build=$mac/scripts/build.sh
stops "a wrong source for the other Mac" "sum of the source" "$remote" "$work/source.tar" "${source/[0-9]/x}" "$work/no"
tar -cf "$work/plain.tar" -C "$work/repo" assistants-app-native
stops "a source without a commit" "names no commit" "$remote" "$work/plain.tar" "$(sum "$work/plain.tar")" "$work/no"
stops "a program that does not compile" "no program" env BROKEN=yes "$remote" "$work/source.tar" "$source" "$work/broken"
"$remote" "$work/source.tar" "$source" "$work/out" >"$work/said"
program=$(sum "$work/out/TrustyVoiceMac")
if grep -q "^program: $program$" "$work/said" && grep -q "^source:  $source$" "$work/said"
then echo "ok: both sums are printed"; else echo "NO SUMS"; bad=1; fi
stops "the folder is not new" "must be new" "$remote" "$work/source.tar" "$source" "$work/out"

: >"$CALLS"
pack() { "$build" stage "$work/out/TrustyVoiceMac" "$program" "$work/source.tar" "$source"; }
pack >"$work/said" 2>&1 || { cat "$work/said"; bad=1; }
app="$mac/dist/stage/Trusty Voice.app"
if [ ! -s "$CALLS" ] && cmp -s "$app/Contents/MacOS/TrustyVoiceMac" "$work/out/TrustyVoiceMac" && grep -q '^Icon: TrustyVoice.icns' "$work/said"
then echo "ok: packed without a compiler"; else echo "NOT PACKED"; bad=1; fi
credits=$(cat "$app/Contents/Resources/Credits.txt")
for file in "$mac"/Licenses/*.txt "$mac"/../TrustyVoiceParakeet/Licenses/*.txt; do
  if [[ $credits == *"$(cat "$file")"* ]]; then echo "ok: the app has $(basename "$file")"; else echo "NOT IN THE APP: $file"; bad=1; fi
done
touch "$app/old"
signed() { env TRUSTY_VOICE_SIGN=developer "$@" "$build" stage "$work/out/TrustyVoiceMac" "$program" "$work/source.tar" "$source"; }
stops "no developer identity" "no Apple Development identity" signed IDENTITY=
stops "a developer signature that fails" "signature failed" signed IDENTITY=ABC NO_KEY=yes
if [ -e "$app/old" ]; then echo "ok: the old app is still there"; else echo "THE OLD APP IS GONE"; bad=1; fi
signed IDENTITY=ABC >"$work/said" 2>&1 || { cat "$work/said"; bad=1; }
if grep -q '^Signed with the local Apple Development identity' "$work/said" && [ ! -e "$app/old" ]
then echo "ok: a developer signature"; else echo "NOT SIGNED"; bad=1; fi
stops "a wrong program" "sum of the program" "$build" two "$mac/scripts/build.sh" "$program" "$work/source.tar" "$source"
stops "a wrong source" "sum of the source" "$build" two "$work/out/TrustyVoiceMac" "$program" "$work/plain.tar" "$source"
stops "an empty sum" "sum of the program" "$build" two "$work/out/TrustyVoiceMac" "" "$work/source.tar" "$source"
stops "a missing sum" "usage" "$build" two "$work/out/TrustyVoiceMac" "$program" "$work/source.tar"
echo more >>"$mac/../TrustyVoice/Sources/a.swift"
stops "a changed file" "not those of the commit" pack
git_here commit -qam two
stops "another commit" "not those of the commit" pack
git_here reset -q --hard HEAD~1
echo more >"$mac/../TrustyVoiceParakeet/new.swift"
stops "a file more in the package" "not in the commit" pack
rm "$mac/../TrustyVoiceParakeet/new.swift"
echo more >"$mac/new.swift"
stops "a file more" "not in the commit" pack
rm "$mac/new.swift"
echo other >"$mac/../TrustyVoice/SpeakerModels/model"
stops "a wrong speaker model" "differ from" pack
echo model >"$mac/../TrustyVoice/SpeakerModels/model"
[ ! -e "$mac/dist/two" ] && [ -z "$(find "$mac" -maxdepth 1 -name '.staging.*')" ] || { echo "SOMETHING IS LEFT"; bad=1; }
[ ! -s "$CALLS" ] || { echo "A COMPILER RAN"; bad=1; }

"$build" normal >"$work/said" 2>&1 || { cat "$work/said"; bad=1; }
if [ "$(cat "$CALLS")" = "build -c release -j 2 --product TrustyVoiceMac" ] && [ -e "$mac/dist/normal/Trusty Voice.app" ]
then echo "ok: the normal way compiles"; else echo "NORMAL WAY IS BROKEN"; bad=1; fi
[ "$bad" -eq 0 ] && echo PASSED
