#!/usr/bin/env bash
# Wrap the macOS host binary into SideScreen.app and a .dmg.
# Must run on macOS. Usage: scripts/package-dmg.sh <path-to-binary> <version>
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${1:?binary path}"
VERSION="${2:-0.4.0}"
APP="$ROOT/dist/macos/SideScreen.app"
DMG="$ROOT/dist/macos/SideScreen-$VERSION.dmg"

rm -rf "$APP" "$DMG"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/SideScreen"
chmod +x "$APP/Contents/MacOS/SideScreen"
sed "s/__VERSION__/$VERSION/g" "$ROOT/packaging/macos/Info.plist.in" > "$APP/Contents/Info.plist"

# Ad-hoc signature so the bundle has a stable identity for Screen Recording
# and Accessibility permissions. Replace with a Developer ID for distribution.
codesign --force --deep --sign - "$APP"

STAGE="$(mktemp -d)"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "SideScreen $VERSION" -srcfolder "$STAGE" -ov -format UDZO "$DMG"
rm -rf "$STAGE"
echo "DMG: $DMG"
