#!/bin/bash
# Why: one command builds the Mac app; each stage has its own path, so an older copy can keep running.
# What: build.sh <stage>, for example test. The first build fetches FluidAudio and WhisperKit from GitHub. The speaker
# models must be there and correct: ../TrustyVoice/scripts/speaker_models.sh fetch. Builds, signs and puts the app at
# dist/<stage>/Trusty Voice.app. It leaves all other copies alone, installs nothing, opens nothing
# and changes no permission. It signs ad hoc, because the developer key
# may make macOS ask a keychain question; TRUSTY_VOICE_SIGN=developer uses that key,
# and without that signature the build ends and the older copy stays.
# build.sh <stage> <program> <sha256> <source.tar> <sha256> compiles nothing: remote-program.sh made the program on
# another Mac from that source and printed both sums. The files here must be those of the commit in the source.
# Test: scripts/test-remote-program.sh, without a compiler or a key. Each build ends with the sums of the models in the app, codesign --verify and scripts/check-icon.sh.
set -euo pipefail
stage=${1:-}
if { [ $# -ne 1 ] && [ $# -ne 5 ]; } || [[ ! $stage =~ ^[a-z0-9][a-z0-9-]*$ ]]; then
  echo "usage: $0 <stage>, for example build-2-history" >&2
  echo "       $0 <stage> <program> <sha256> <source.tar> <sha256>, with a program from remote-program.sh" >&2
  exit 64
fi
staging='' ready=''
trap '[ -z "$staging" ] || rm -rf "$staging"; [ -z "$ready" ] || rm -f "$ready"' EXIT
fail() { echo "error: $1" >&2; exit 1; }
sum() { shasum -a 256 "$1" | cut -d' ' -f1; }
if [ $# -eq 5 ]; then
  [ "$(sum "$4")" = "$5" ] || fail "the sum of the source does not match."
  commit=$(git get-tar-commit-id <"$4") || fail "the source names no commit."
  # Its own copy, so that the file that was compared is the file in the app.
  ready=$(mktemp "${TMPDIR:-/tmp}/trusty-voice-program.XXXXXX")
  cp "$2" "$ready"
  [ "$(sum "$ready")" = "$3" ] || fail "the sum of the program does not match."
fi
cd "$(dirname "$0")/.."
if [ -n "$ready" ]; then
  parts=(. ../TrustyVoiceParakeet ../TrustyVoiceKit ../TrustyVoice/Sources ../TrustyVoice/Licenses ../TrustyVoice/scripts ../TrustyVoice/SpeakerModels.sha256
    ../iPhone/Views/MobilePairing.swift ../Sources/TrustyDesktop/PairingWire.swift ../Sources/TrustyDesktop/RequestSigning.swift ../Sources/TrustyDesktop/SignInWindow.swift)
  git diff --quiet "$commit" -- "${parts[@]}" || fail "the files here are not those of the commit $commit."
  [ -z "$(git ls-files --others --exclude-standard -- "${parts[@]}")" ] || fail "there are files here that are not in the commit."
fi
app="dist/$stage/Trusty Voice.app"
if pgrep -f "$PWD/$app/Contents/MacOS/TrustyVoiceMac" >/dev/null; then
  echo "error: this copy of Trusty Voice is running. Quit it from its menu, then build again." >&2
  exit 1
fi
# The app never downloads these, so a missing or changed file ends the build here.
speakers=../TrustyVoice
"$speakers/scripts/speaker_models.sh" check
# scripts/make-icon.sh made these; the build only copies them. No CFBundleIconFile ends the build here too.
icon=$(plutil -extract CFBundleIconFile raw scripts/Info.plist)
for file in "$icon.icns" MenuMark{,@2x}.png; do
  [ -s "Resources/$file" ] || { echo "error: Resources/$file is missing. Run scripts/make-icon.sh." >&2; exit 1; }
done
staging=$(mktemp -d ./.staging.XXXXXX)
next="$staging/Trusty Voice.app"

if [ -z "$ready" ]; then
  nice -n 15 swift build -c release -j 2 --product TrustyVoiceMac
  program=.build/release/TrustyVoiceMac
else
  program=$ready
  echo "Not compiled here: program $3 from commit $commit"
fi
mkdir -p "$next/Contents/MacOS" "$next/Contents/Resources" "dist/$stage"
cp scripts/Info.plist "$next/Contents/Info.plist"
cp "$program" "$next/Contents/MacOS/TrustyVoiceMac"
chmod 755 "$next/Contents/MacOS/TrustyVoiceMac"
cp "Resources/$icon.icns" Resources/MenuMark{,@2x}.png Resources/TrustyVoice.sdef "$next/Contents/Resources/"
cp -R "$speakers/SpeakerModels" "$next/Contents/Resources/SpeakerModels"
cp "$speakers/SpeakerModels.sha256" "$next/Contents/Resources/SpeakerModels.sha256"
(cd "$next/Contents/Resources/SpeakerModels" && shasum -a 256 --check --strict --quiet ../SpeakerModels.sha256)
# "Credits and Licenses" in the menu opens this file. Parts of TrustyVoiceKit derive from Muesli for iOS.
licenses=../TrustyVoice/Licenses
credit() { printf '\n==== %s ====\n\n' "$1"; cat "$2"; }
{
  echo "Trusty Voice for the Mac: credits and licenses"
  credit "Parakeet model" ../TrustyVoiceParakeet/Licenses/Parakeet-CREDITS.txt
  credit "Speaker models" "$licenses/SpeakerModels-CREDITS.txt"
  credit "Speaker models, notice of Fluid Inference" "$licenses/SpeakerModels-NOTICE.txt"
  credit "Creative Commons Attribution 4.0 International, for the Parakeet model and the speaker models" "$licenses/SpeakerModels-LICENSE.txt"
  credit "FluidAudio 0.18.8, runs the Parakeet model and the speaker models (github.com/FluidInference/FluidAudio)" "$licenses/FluidAudio-LICENSE.txt"
  credit "fastcluster, part of FluidAudio (github.com/fastcluster/fastcluster)" "$licenses/fastcluster-LICENSE.txt"
  credit "VBx, part of FluidAudio (github.com/BUTSpeechFIT/VBx)" "$licenses/VBx-LICENSE.txt"
  credit "Whisper model and tokenizer" Licenses/Whisper-CREDITS.txt
  credit "WhisperKit 1.2.0, runs the Whisper model (github.com/argmaxinc/argmax-oss-swift)" Licenses/WhisperKit-LICENSE.txt
  credit "Notices of WhisperKit, with the Apache License 2.0" Licenses/WhisperKit-NOTICES.txt
  credit "Muesli for iOS, parts of the sound capture and conversion (github.com/Muesli-HQ/muesli-ios)" ../TrustyVoiceKit/LICENSE-muesli-ios
} >"$next/Contents/Resources/Credits.txt"

if [ "${TRUSTY_VOICE_SIGN:-adhoc}" = developer ]; then
  # The hash stays in this variable; neither it nor the name is printed.
  signer=$(security find-identity -v -p codesigning | awk '/"Apple Development/ { print $2; exit }') || true
  [ -n "$signer" ] || fail "there is no Apple Development identity on this Mac."
  # The alarm ends a codesign that waits for an answer to a keychain question.
  /usr/bin/perl -e 'alarm 20; exec @ARGV' codesign --force --sign "$signer" "$next" >/dev/null 2>&1 ||
    fail "the developer signature failed. macOS may have asked for the key."
  echo "Signed with the local Apple Development identity: permissions survive a rebuild."
else
  codesign --force --sign - "$next" 2>/dev/null
  echo "Signed ad hoc: after each rebuild, allow Accessibility and the microphone again."
fi
codesign --verify --strict "$next"
scripts/check-icon.sh "$next"

rm -rf "$app"
mv "$next" "$app"
echo "Built: $PWD/$app, version $(plutil -extract CFBundleVersion raw scripts/Info.plist)"
echo "Start: open \"$PWD/$app\""
