#!/bin/bash
# Why: a check that never fails proves nothing.
# What: makes a small signed app without a program of ours, runs check-icon.sh on it, then breaks one thing at a time.
# It opens nothing and needs no compiler. Exit 0 only when the good app passes and each broken one fails.
# Test: this is the test of check-icon.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
make() {
  mkdir -p "$1/Contents/MacOS" "$1/Contents/Resources"
  cp /usr/bin/true "$1/Contents/MacOS/TrustyVoiceMac"
  cp scripts/Info.plist "$1/Contents/Info.plist"
  cp Resources/TrustyVoice.icns Resources/MenuMark{,@2x}.png "$1/Contents/Resources/"
}
sign() { codesign --force --sign - "$1" 2>/dev/null; }
bad=0
refused() {
  local text
  if text=$(scripts/check-icon.sh "$1" 2>&1); then echo "NOT NOTICED: $2"; bad=1
  elif [[ $text == *"ICON CHECK FAILED: $3"* ]]; then echo "ok: $2"
  else echo "OTHER ANSWER: $2: $text"; bad=1; fi
}
make "$work/good.app"; sign "$work/good.app"
scripts/check-icon.sh "$work/good.app" || bad=1

make "$work/a.app"; rm "$work/a.app/Contents/Resources/TrustyVoice.icns"; sign "$work/a.app"
refused "$work/a.app" "no icon file" "TrustyVoice.icns is missing"
make "$work/b.app"; plutil -remove CFBundleIconFile "$work/b.app/Contents/Info.plist"; sign "$work/b.app"
refused "$work/b.app" "no name in Info.plist" "Info.plist names no icon"
make "$work/c.app"; iconutil -c iconset -o "$work/c.iconset" Resources/TrustyVoice.icns; rm "$work/c.iconset/icon_256x256.png"
iconutil -c icns -o "$work/c.app/Contents/Resources/TrustyVoice.icns" "$work/c.iconset"; sign "$work/c.app"
refused "$work/c.app" "a size is missing" "sizes in the icon"
make "$work/d.app"; rm "$work/d.app/Contents/Resources/MenuMark"@2x.png; sign "$work/d.app"
refused "$work/d.app" "no menu mark" "MenuMark""@2x.png is missing"
make "$work/e.app"; sign "$work/e.app"; cp Resources/MenuMark.png "$work/e.app/Contents/Resources/late.png"
refused "$work/e.app" "a file added after signing" "the signature is not valid"
make "$work/f.app"; sign "$work/f.app"; touch "$work/f.app/"$'Icon\r'
refused "$work/f.app" "a Finder icon on the bundle" "the "
[ "$bad" -eq 0 ] && echo PASSED
