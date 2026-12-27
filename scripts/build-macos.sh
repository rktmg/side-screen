#!/usr/bin/env bash
# Build dist/macos/SideScreen-<version>.dmg (Intel + Apple silicon, macOS 11+).
# Needs only Rust and the Xcode command line tools.
#
# Set SIDESCREEN_APK to the phone app of the same version to put it inside the
# Mac app, which then offers to install it on the phone.
set -euo pipefail
cd "$(dirname "$0")/.."
[[ "$(uname -s)" == "Darwin" ]] || { echo "ERROR: must run on macOS" >&2; exit 2; }

export MACOSX_DEPLOYMENT_TARGET=11.0
VERSION="$(sed -n '/workspace.package/,/^$/s/^version *= *"\(.*\)"/\1/p' Cargo.toml)"
APP="dist/macos/SideScreen.app"
DMG="dist/macos/SideScreen-$VERSION.dmg"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

BINARIES=()
for TARGET in x86_64-apple-darwin aarch64-apple-darwin; do
    rustup target add "$TARGET"
    cargo build --release --locked --target "$TARGET" -p sidescreen-macos-host
    BINARIES+=("target/$TARGET/release/sidescreen-macos-host")
done

rm -rf "$APP" "$DMG"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create "${BINARIES[@]}" -output "$APP/Contents/MacOS/SideScreen"
sed "s/__VERSION__/$VERSION/g" packaging/macos/Info.plist.in > "$APP/Contents/Info.plist"

mkdir "$WORK/icon.iconset"
for size in 16 32 128 256 512; do
    sips -z $size $size packaging/macos/icon.png --out "$WORK/icon.iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z $double $double packaging/macos/icon.png --out "$WORK/icon.iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$WORK/icon.iconset" -o "$APP/Contents/Resources/AppIcon.icns"

# Before signing, which covers it.
if [[ -n "${SIDESCREEN_APK:-}" ]]; then
    cp "$SIDESCREEN_APK" "$APP/Contents/Resources/SideScreen.apk"
    echo "the DMG includes the phone app"
fi

# "-" is an ad-hoc signature. Set CODESIGN_IDENTITY to a Developer ID to sign
# for distribution.
codesign --force --options runtime --sign "${CODESIGN_IDENTITY:--}" "$APP"
codesign --verify --strict --verbose=2 "$APP"

mkdir "$WORK/dmg"
cp -R "$APP" "$WORK/dmg/"
ln -s /Applications "$WORK/dmg/Applications"
hdiutil create -quiet -volname "SideScreen" -srcfolder "$WORK/dmg" -ov -format UDZO "$DMG"
lipo -info "$APP/Contents/MacOS/SideScreen"
ls -l "$DMG"
