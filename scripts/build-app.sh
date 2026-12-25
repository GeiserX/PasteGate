#!/bin/bash
# Builds PasteGate.app for Apple silicon and Intel, signed ad hoc. That runs on
# this Mac. Other Macs need a Developer ID signature, which is not done here.
#
#   scripts/build-app.sh [FOLDER]      (default: target/app)
set -euo pipefail

cd "$(dirname "$0")/.."
out=${1:-target/app}
# "Open at login" uses SMAppService, which exists since macOS 13.
export MACOSX_DEPLOYMENT_TARGET=13.0

target_folder=$(cargo metadata --no-deps --format-version 1 |
  /usr/bin/plutil -extract target_directory raw -o - -)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
[ -n "$version" ]

binaries=()
for target in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --locked --release -p pastegate --target "$target"
  binaries+=("$target_folder/$target/release/pastegate")
done

app="$out/PasteGate.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp crates/pastegate/assets/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
lipo -create "${binaries[@]}" -output "$app/Contents/MacOS/pastegate"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key>
	<string>io.github.geiserx.pastegate</string>
	<key>CFBundleName</key>
	<string>PasteGate</string>
	<key>CFBundleExecutable</key>
	<string>pastegate</string>
	<key>CFBundleIconFile</key>
	<string>AppIcon</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleShortVersionString</key>
	<string>$version</string>
	<key>CFBundleVersion</key>
	<string>$version</string>
	<key>LSMinimumSystemVersion</key>
	<string>$MACOSX_DEPLOYMENT_TARGET</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSHumanReadableCopyright</key>
	<string>GPL-3.0-or-later</string>
</dict>
</plist>
PLIST

plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
[ "$(lipo -archs "$app/Contents/MacOS/pastegate")" = "x86_64 arm64" ]
echo "$app"
