#!/usr/bin/env bash
# Build the macOS host (Intel, macOS 11+) and package it as a DMG.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
[[ "$(uname -s)" == "Darwin" ]] || { echo "ERROR: must run on macOS" >&2; exit 2; }

export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
TARGET="${MAC_RUST_TARGET:-x86_64-apple-darwin}"
VERSION="${VERSION:-0.4.0}"

echo "[1/4] checks"
bash scripts/check.sh

echo "[2/4] release build ($TARGET, min macOS $MACOSX_DEPLOYMENT_TARGET)"
rustup target add "$TARGET" >/dev/null
cargo build --release --target "$TARGET" -p sidescreen-macos-host

echo "[3/4] binary"
BIN="target/$TARGET/release/sidescreen-macos-host"
file "$BIN"

echo "[4/4] DMG"
bash scripts/package-dmg.sh "$BIN" "$VERSION"
