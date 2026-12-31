#!/bin/bash
# Build and sign the Mac app. With --install as first argument, a successful
# build is then given to scripts/install-ta-mac-app.sh with the other arguments.
set -eu
cd "$(dirname "$0")/.."
install=0
if [ "${1:-}" = "--install" ]; then
  install=1
  shift
fi
# What the app is compiled and copied from, the local packages of Package.swift
# included. The selftest of the install script fails for a package not named here.
sources=(Sources Artwork NativeSession 'Package*.swift' 'TrustyVoiceParakeet/Package*.swift'
  TrustyVoiceParakeet/Sources TrustyVoiceParakeet/Licenses TrustyVoice/Licenses
  ':(exclude)NativeSession/__pycache__')
# Files that no commit has: changes in the checkout, and in the folders above
# also ignored files, which the build would take all the same.
foreign_files() {
  git status --porcelain --untracked-files=all && git ls-files --others -- "${sources[@]}"
}
# The commit that this checkout equals, or nothing.
source_commit() {
  local files
  files=$(foreign_files) || return 0
  if [ -z "$files" ]; then git rev-parse --verify HEAD || true; fi
}
commit=$(source_commit)
# #14910: CFBundleVersion is the commit count of HEAD, so each new commit's build has a higher
# number than the one before. The app shows it in its header.
build_number=$(git rev-list --count HEAD)
if ! [[ "$build_number" =~ ^[1-9][0-9]*$ ]]; then
  echo "error: the build number from git rev-list --count HEAD is not a positive integer: $build_number" >&2
  exit 1
fi
if [ "$install" = 1 ] && [ -z "$commit" ]; then
  echo "error: --install needs a checkout without uncommitted changes, and no ignored files among the sources:" >&2
  foreign_files >&2 || true
  exit 1
fi
signer=${TRUSTY_MAC_SIGN_IDENTITY:-}
if [ -z "$signer" ]; then
  echo "error: TRUSTY_MAC_SIGN_IDENTITY is not set." >&2
  echo "Set it to your codesign identity, for example 'Developer ID Application: <name> (<team id>)'." >&2
  exit 1
fi
app="Trusty Assistants.app"
# Identifier prefixes: Config/Local.xcconfig, else the neutral Shared.xcconfig default.
app_ids=$(/opt/homebrew/bin/python3 -I NativeSession/local_ids.py TA_APP_ID_PREFIX)
service_ids=$(/opt/homebrew/bin/python3 -I NativeSession/local_ids.py TA_SERVICE_ID_PREFIX)
# Passkey relying-party id; empty turns passkeys off and signs as before. A set
# one adds the webcredentials entitlement, which macOS honours only with a
# provisioning profile for this App ID, so the build needs one.
passkey_domain=$(/opt/homebrew/bin/python3 -I NativeSession/local_ids.py TA_PASSKEY_DOMAIN)
profile=${TRUSTY_MAC_PROVISIONING_PROFILE:-}
if [ -n "$passkey_domain" ] && [ ! -f "$profile" ]; then
  echo "error: TA_PASSKEY_DOMAIN is set, so TRUSTY_MAC_PROVISIONING_PROFILE must name the app's .provisionprofile." >&2
  exit 1
fi
# Publish only a complete, verified bundle. Keep staging on the same volume.
staging=$(mktemp -d "./.trusty-build.XXXXXXXX")
trap 'rm -rf "$staging"' EXIT
candidate="$staging/$app"
contents="$candidate/Contents"
/opt/homebrew/bin/python3 -I -c 'import cryptography; from websockets.sync.client import connect'
swift build -c release -j 3
mkdir -p "$contents/MacOS" "$contents/Resources"
cat > "$contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>TrustyAssistants</string>
<key>CFBundleIconFile</key><string>TrustyAssistants.icns</string>
<key>CFBundleDisplayName</key><string>Trusty Assistants</string>
<key>CFBundleName</key><string>Trusty Assistants</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>NSContactsUsageDescription</key><string>Sync contacts reads the names, email addresses, phone numbers, companies and job titles of one account into your assistant’s knowledge on this Mac. It runs only when you tap it.</string>
<key>NSMicrophoneUsageDescription</key><string>Dictate messages and listen locally for Hey Trusty while wake-word standby is on.</string>
<key>NSSpeechRecognitionUsageDescription</key><string>Transcribe your speech into an editable chat draft. Audio may be processed by Apple when on-device recognition is unavailable.</string>
</dict></plist>
PLIST
plutil -insert CFBundleIdentifier -string "$app_ids.nativeprototype" "$contents/Info.plist"
plutil -insert TAAppIDPrefix -string "$app_ids" "$contents/Info.plist"
plutil -insert TAServiceIDPrefix -string "$service_ids" "$contents/Info.plist"
plutil -insert TAPasskeyDomain -string "$passkey_domain" "$contents/Info.plist"
plutil -insert TrustyBuildID -string "$(uuidgen)" "$contents/Info.plist"
plutil -insert CFBundleVersion -string "$build_number" "$contents/Info.plist"
swift NativeSession/enroll.swift > "$contents/Resources/enrollment.json.next"
mv "$contents/Resources/enrollment.json.next" "$contents/Resources/enrollment.json"
swift NativeSession/enroll.swift --mac-unlock > "$contents/Resources/mac-unlock.json"
NativeSession/build-icon.sh "$contents/Resources/TrustyRobot.icns"
cp Artwork/TrustyAssistants.icns "$contents/Resources/"
mkdir -p "$contents/Resources/Fonts"
cp Sources/TrustyDesktop/Resources/Fonts/* "$contents/Resources/Fonts/"
# Links to the texts of another app: -L copies the texts. A missing one ends the build.
cp -L TrustyVoiceParakeet/Licenses/{CC-BY-4.0,FluidAudio-LICENSE,Parakeet-CREDITS,fastcluster-LICENSE}.txt "$contents/Resources/"
cp NativeSession/{gateway,marin_speech,marin_usage,speech_pauses,spoken_numbers,upstream_peer}.py "$contents/Resources/"
cp .build/release/TrustyDesktop "$contents/MacOS/TrustyAssistants.next"
mv "$contents/MacOS/TrustyAssistants.next" "$contents/MacOS/TrustyAssistants"
# Record the commit only when the checkout was the same before and after the build.
if [ -n "$commit" ] && [ "$(source_commit)" = "$commit" ]; then
  plutil -insert TrustySourceCommit -string "$commit" "$contents/Info.plist"
fi
sign_args=()
if [ -n "$passkey_domain" ]; then
  cp "$profile" "$contents/embedded.provisionprofile"
  /opt/homebrew/bin/python3 -I NativeSession/local_ids.py --entitlements NativeSession/TrustyAssistants.entitlements \
    > "$staging/app.entitlements"
  sign_args=(--entitlements "$staging/app.entitlements")
fi
codesign --force --sign "$signer" ${sign_args[@]+"${sign_args[@]}"} "$candidate"
codesign --verify --strict "$candidate"
/opt/homebrew/bin/python3 - "$candidate" "$app" <<'PYTHON'
import ctypes
import os
import sys

source, destination = sys.argv[1:]
if os.path.exists(destination):
    libc = ctypes.CDLL(None, use_errno=True)
    # Darwin RENAME_SWAP atomically exchanges two non-empty directories.
    if libc.renamex_np(os.fsencode(source), os.fsencode(destination), 2) != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))
else:
    os.rename(source, destination)
PYTHON
if [ "$install" = 1 ]; then
  ../scripts/install-ta-mac-app.sh --source "$PWD/$app" "$@"
fi
