#!/usr/bin/env bash
# Build dist/android/SideScreen.apk with only Rust and the Android SDK/NDK.
#
# Needs ANDROID_HOME (or ANDROID_SDK_ROOT) with build-tools 35+, a platform
# (android-35 or newer) and an NDK r26+. To sign with your own key set
# ANDROID_KEYSTORE, ANDROID_KEYSTORE_PASSWORD and ANDROID_KEY_ALIAS; otherwise
# a throw-away test key is created.
set -euo pipefail
cd "$(dirname "$0")/.."

SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Library/Android/sdk}}"
[[ -d "$SDK" ]] || { echo "ERROR: Android SDK not found; set ANDROID_HOME" >&2; exit 2; }
newest() { ls -d "$1"/* 2>/dev/null | sort -V | tail -1; }
TOOLS="$(newest "$SDK/build-tools")"
JAR="$(ls "$SDK"/platforms/android-3[5-9]*/android.jar | sort -V | tail -1)"
NDK="${ANDROID_NDK_HOME:-$(newest "$SDK/ndk")}"
BIN="$(ls -d "$NDK"/toolchains/llvm/prebuilt/*/bin | head -1)"
echo "build-tools: $TOOLS"; echo "platform:    $JAR"; echo "NDK:         $NDK"

VERSION="$(sed -n '/workspace.package/,/^$/s/^version *= *"\(.*\)"/\1/p' Cargo.toml)"
IFS=. read -r MAJOR MINOR PATCH <<<"$VERSION"
CODE=$((MAJOR * 10000 + MINOR * 100 + PATCH))
MIN_SDK=28 # Android 9
TARGET_SDK=35

OUT="$PWD/target/apk"
rm -rf "$OUT"; mkdir -p "$OUT/lib" dist/android

# Phones are arm64; x86_64 serves the emulator and Chromebooks.
for pair in "aarch64-linux-android arm64-v8a" "x86_64-linux-android x86_64"; do
    read -r TARGET ABI <<<"$pair"
    rustup target add "$TARGET"
    VAR="CARGO_TARGET_$(tr 'a-z-' 'A-Z_' <<<"$TARGET")"
    export "${VAR}_LINKER=$BIN/${TARGET}${MIN_SDK}-clang"
    # Android 15 devices may use 16 KB memory pages.
    export "${VAR}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384"
    cargo build --release --locked --target "$TARGET" -p sidescreen-android-client
    mkdir -p "$OUT/lib/$ABI"
    cp "target/$TARGET/release/libsidescreen_android_client.so" "$OUT/lib/$ABI/"
done

"$TOOLS/aapt2" compile --dir platforms/android/res -o "$OUT/res.zip"
"$TOOLS/aapt2" link -o "$OUT/unsigned.apk" -I "$JAR" \
    --manifest platforms/android/AndroidManifest.xml \
    --min-sdk-version "$MIN_SDK" --target-sdk-version "$TARGET_SDK" \
    --version-code "$CODE" --version-name "$VERSION" "$OUT/res.zip"
# Stored uncompressed so Android maps the libraries straight from the APK.
(cd "$OUT" && zip -q -X -0 -r unsigned.apk lib)
"$TOOLS/zipalign" -f -P 16 4 "$OUT/unsigned.apk" "$OUT/aligned.apk"

if [[ -z "${ANDROID_KEYSTORE:-}" ]]; then
    ANDROID_KEYSTORE="$OUT/test.keystore"
    ANDROID_KEYSTORE_PASSWORD=android
    ANDROID_KEY_ALIAS=test
    keytool -genkeypair -keystore "$ANDROID_KEYSTORE" -storepass android -keypass android \
        -alias test -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=SideScreen test build" 2>/dev/null
    echo "NOTE: signed with a throw-away test key"
fi
KS_PASS="$ANDROID_KEYSTORE_PASSWORD" "$TOOLS/apksigner" sign \
    --ks "$ANDROID_KEYSTORE" --ks-pass env:KS_PASS --ks-key-alias "$ANDROID_KEY_ALIAS" \
    --out dist/android/SideScreen.apk "$OUT/aligned.apk"
rm -f dist/android/SideScreen.apk.idsig
"$TOOLS/apksigner" verify --verbose dist/android/SideScreen.apk | head -5
"$TOOLS/zipalign" -c -P 16 4 dist/android/SideScreen.apk
# What Android will read, not what this script meant.
BADGING="$("$TOOLS/aapt2" dump badging dist/android/SideScreen.apk)"
for want in "package: name='com.sidescreen.client' versionCode='$CODE' versionName='$VERSION'" "(minS|s)dkVersion:'$MIN_SDK'" "targetSdkVersion:'$TARGET_SDK'"; do
    grep -E "^$want" <<<"$BADGING" || { echo "ERROR: the APK does not say $want" >&2; exit 1; }
done
ls -l dist/android/SideScreen.apk
