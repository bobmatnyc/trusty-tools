#!/bin/bash
# Why: a missing icon or a broken signature shows only on the user's Mac, and late.
# What: check-icon.sh <Trusty Voice.app>. Reads the finished app and changes nothing: the strict signature, the icon
# named in Info.plist with all its sizes, both menu marks, and no Finder icon on the bundle, which breaks the signature.
# Test: scripts/test-check-icon.sh.
set -euo pipefail
[ $# -eq 1 ] || { echo "usage: $0 <Trusty Voice.app>" >&2; exit 64; }
app=${1%/}
fail() { echo "ICON CHECK FAILED: $1" >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT

codesign --verify --strict "$app" || fail "the signature is not valid"
[ ! -e "$app/"$'Icon\r' ] || fail "the bundle has a Finder icon"
if xattr "$app" | grep -qx com.apple.FinderInfo; then fail "the bundle has Finder information"; fi
name=$(plutil -extract CFBundleIconFile raw "$app/Contents/Info.plist") || fail "Info.plist names no icon"
file="$app/Contents/Resources/${name%.icns}.icns"
[ -s "$file" ] || fail "$name.icns is missing"
iconutil -c iconset -o "$work/icon.iconset" "$file" || fail "$name.icns cannot be read"

size() { sips -g pixelWidth -g pixelHeight "$1" | awk '/pixel/ { print $2 }' | paste -sd x -; }
# make-icon.sh says why 16x16 and 32x32 are not there.
expected="128x128 128x128@2x 16x16@2x 256x256 256x256@2x 32x32@2x 512x512 512x512@2x"
found=$(cd "$work/icon.iconset" && printf '%s\n' *.png | sed -e 's/^icon_//' -e 's/\.png$//' | LC_ALL=C sort | paste -sd ' ' -)
[ "$found" = "$expected" ] || fail "sizes in the icon: $found"
for part in $expected; do
  points=${part%%x*} pixels=${part%%x*}
  if [[ $part == *@2x ]]; then pixels=$((points * 2)); fi
  [ "$(size "$work/icon.iconset/icon_$part.png")" = "${pixels}x$pixels" ] || fail "icon_$part has a wrong size"
done
for mark in MenuMark{.png:19x18,@2x.png:38x36}; do
  picture="$app/Contents/Resources/${mark%%:*}"
  [ -s "$picture" ] && [ "$(size "$picture")" = "${mark##*:}" ] || fail "${mark%%:*} is missing or has a wrong size"
  sips -g hasAlpha "$picture" | grep -q 'hasAlpha: yes' || fail "${mark%%:*} has no alpha"
done
echo "Icon: $name.icns with $found; both menu marks; strict signature valid."
