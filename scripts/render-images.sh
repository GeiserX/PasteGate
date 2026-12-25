#!/bin/bash
# Renders the pictures that are made from the SVG files in docs/images: the icon
# of the app and the social preview. Run it after a change to icon.svg or
# banner.svg and commit the result. It needs rsvg-convert (brew install librsvg).
set -euo pipefail

cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Apple's icon grid: the tile takes 824 of 1024 points, so it is as large as the
# icons next to it in Finder.
iconset="$work/AppIcon.iconset"
mkdir "$iconset"
render_icon() {
  local tile=$(($1 * 824 / 1024)) margin
  # An odd difference would put the tile half a pixel off.
  tile=$((tile + ($1 - tile) % 2))
  margin=$((($1 - tile) / 2))
  rsvg-convert --page-width "$1" --page-height "$1" --left "$margin" --top "$margin" \
    --width "$tile" --height "$tile" docs/images/icon.svg --output "$iconset/$2.png"
}
for points in 16 32 128 256 512; do
  render_icon "$points" "icon_${points}x${points}"
  render_icon $((points * 2)) "icon_${points}x${points}@2x"
done
iconutil --convert icns --output crates/pastegate/assets/AppIcon.icns "$iconset"

# GitHub shows the social preview at 2:1. The banner is 4:1 on one flat colour.
rsvg-convert --page-width 1280 --page-height 640 --top 160 --background-color '#FF4B2B' \
  docs/images/banner.svg --output docs/images/social-preview.png
