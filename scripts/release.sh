#!/usr/bin/env bash
# Put the two installers side by side with their checksums and a manifest.
# Usage: release.sh SideScreen-x.y.z.dmg SideScreen.apk [folder]
set -euo pipefail
[[ $# -ge 2 ]] || { echo "usage: $0 <dmg> <apk> [folder]" >&2; exit 2; }
DMG="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
APK="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
cd "$(dirname "$0")/.."
OUT="${3:-dist/release}"
VERSION="$(sed -n '/workspace.package/,/^$/s/^version *= *"\(.*\)"/\1/p' Cargo.toml)"
COMMIT="$(git rev-parse HEAD)"
sha() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }

mkdir -p "$OUT"
cp "$DMG" "$OUT/SideScreen.dmg"
cp "$APK" "$OUT/SideScreen.apk"
cd "$OUT"
sha SideScreen.dmg SideScreen.apk > SHA256SUMS
entry() {
    printf '    {"name": "%s", "bytes": %s, "sha256": "%s"}' "$1" "$(($(wc -c < "$1")))" "$(sha "$1" | cut -d' ' -f1)"
}
# APK_KEY says who signed the phone app; without a kept key it is not a release.
{
    printf '{\n  "version": "%s",\n  "commit": "%s",\n' "$VERSION" "$COMMIT"
    printf '  "apk_key": "%s",\n  "mac_signature": "ad hoc, not notarized",\n' "${APK_KEY:-throw-away test key}"
    printf '  "files": [\n%s,\n%s\n  ]\n}\n' "$(entry SideScreen.dmg)" "$(entry SideScreen.apk)"
} > manifest.json
cat manifest.json
