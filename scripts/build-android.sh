#!/usr/bin/env bash
# Build the Android client APK (arm64). Needs ANDROID_NDK_HOME.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

TARGET="${ANDROID_RUST_TARGET:-aarch64-linux-android}"
[[ -n "${ANDROID_NDK_HOME:-}" ]] || { echo "ERROR: set ANDROID_NDK_HOME" >&2; exit 2; }

rustup target add "$TARGET"
command -v cargo-apk2 >/dev/null || cargo install cargo-apk2 --locked

echo "Building APK ($TARGET, Android 8.0+)"
cargo apk2 build --release --target "$TARGET" -p sidescreen-android-client

APK="$(find target -name '*.apk' -path '*release*' | head -1)"
[[ -n "$APK" ]] || { echo "ERROR: APK not found" >&2; exit 1; }
mkdir -p dist/android
cp "$APK" dist/android/SideScreen.apk
echo "APK: dist/android/SideScreen.apk"
