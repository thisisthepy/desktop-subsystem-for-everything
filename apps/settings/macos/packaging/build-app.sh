#!/usr/bin/env bash
# Builds "DSX Settings.app", which goes into the folder of the subsystems' programs.
#
#   build-app.sh <version> <folder>
set -euo pipefail

version="$1"
mkdir -p "$2"
folder="$(cd "$2" && pwd)"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
own="$(dirname "$here")"

swift build -c release --package-path "$own"
built="$(swift build -c release --package-path "$own" --show-bin-path)"

app="$folder/DSX Settings.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/texts"
cp "$built/DsxSettings" "$app/Contents/MacOS/DsxSettings"
cp "$own"/../texts/*.json "$app/Contents/Resources/texts/"
sed "s/@VERSION@/$version/g" "$here/Info.plist" > "$app/Contents/Info.plist"

# The icon in the sizes that macOS asks for, from the logo.
icons="$(mktemp -d)/DsxSettings.iconset"
mkdir -p "$icons"
logo="$here/logo.png"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$logo" --out "$icons/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$logo" --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/DsxSettings.icns"
rm -rf "$(dirname "$icons")"

# Signed for this Mac, as Apple silicon runs no program without a signature.
codesign --force --sign - "$app"
