#!/bin/bash
# Why: the Mac app has the icon of the iPhone app, in the shape that Mac icons have.
# What: make-icon.sh. Run by hand after a change of ../Artwork/trusty-voice.svg; commit the results in Resources/.
# The build only copies them. TrustyVoice.icns: the drawing in a rounded square of 824 in a canvas of 1024, each size
# drawn from the vectors. MenuMark.png and its @2x form: the robot alone, one colour with alpha, eyes and bars cut out.
# It needs rsvg-convert (librsvg) and iconutil (macOS).
# Test: scripts/check-icon.sh, which the build runs on the app.
set -euo pipefail
cd "$(dirname "$0")/.."
source=../Artwork/trusty-voice.svg
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
robot=$(sed -n '/<g /,/<\/g>/p' "$source")
[ -n "$robot" ] && [ "$(grep -c 'fill="#2B1C12"/>' <<<"$robot")" -eq 2 ] ||
  { echo "error: $source has another form; look at this script." >&2; exit 1; }
mkdir -p Resources "$work/TrustyVoice.iconset"

# draw <pixels> <margin> <file>. The margin is 100 of 1024, in whole pixels, so that the edge is sharp.
draw() {
  cat >"$work/icon.svg" <<SVG
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 $1 $1">
  <clipPath id="shape"><rect x="$2" y="$2" width="$(($1 - 2 * $2))" height="$(($1 - 2 * $2))" rx="$(bc <<<"scale=4; ($1 - 2 * $2) * 0.225")"/></clipPath>
  <g clip-path="url(#shape)"><g transform="translate($2 $2) scale($(bc <<<"scale=6; ($1 - 2 * $2) / 64"))">
    <rect width="64" height="64" fill="#2B1C12"/>
    $robot
  </g></g>
</svg>
SVG
  rsvg-convert -w "$1" -h "$1" "$work/icon.svg" -o "$work/TrustyVoice.iconset/$3.png"
}
# No icon_16x16 and icon_32x32: macOS 26 draws an app that has them on a grey plate at these sizes on an ordinary
# screen. Without them it makes both from the larger ones, without a plate.
draw 32 3 icon_16x16@2x
draw 64 6 icon_32x32@2x
draw 128 12 icon_128x128
draw 256 25 icon_128x128@2x
draw 256 25 icon_256x256
draw 512 50 icon_256x256@2x
draw 512 50 icon_512x512
draw 1024 100 icon_512x512@2x
iconutil -c icns -o Resources/TrustyVoice.icns "$work/TrustyVoice.iconset"

# White stays and black goes: a mask takes its alpha from the brightness. Without the scale of the icon and with
# three units for a pixel, each bar and each gap is exactly one pixel wide at 19 x 18.
mask=$(sed -e '/<g /d' -e '/<\/g>/d' -e 's/#2B1C12/#000000/g' -e 's/#E9B98A/#FFFFFF/g' -e 's/#D97742/#FFFFFF/g' <<<"$robot")
cat >"$work/mark.svg" <<SVG
<svg xmlns="http://www.w3.org/2000/svg" viewBox="3.5 3 57 54">
  <mask id="robot" maskUnits="userSpaceOnUse" x="0" y="0" width="64" height="64">$mask</mask>
  <rect width="64" height="64" fill="#000000" mask="url(#robot)"/>
</svg>
SVG
rsvg-convert -w 19 -h 18 "$work/mark.svg" -o Resources/MenuMark.png
rsvg-convert -w 38 -h 36 "$work/mark.svg" -o "Resources/MenuMark"@2x.png
echo "Made: Resources/TrustyVoice.icns, MenuMark.png and its @2x form"
