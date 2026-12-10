#!/bin/bash
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/Robot.iconset"
for points in 16 32 128 256 512; do
    for scale in 1 2; do
        suffix=""
        if [ "$scale" = 2 ]; then suffix="@2x"; fi
        pixels=$((points * scale))
        rsvg-convert -w "$pixels" -h "$pixels" Artwork/trusty-robot.svg \
            -o "$tmp/Robot.iconset/icon_${points}x${points}${suffix}.png"
    done
done
iconutil -c icns "$tmp/Robot.iconset" -o "$1"
