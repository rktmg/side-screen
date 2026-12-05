#!/usr/bin/env bash
# Run all checks and the macOS build. Android build is separate (requires NDK).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

echo "=== SideScreen — Workspace checks ==="
echo ""

echo "[1/4] cargo fmt --check..."
cargo fmt --all -- --check || { echo "Run: cargo fmt --all"; exit 1; }

echo "[2/4] cargo check --workspace..."
cargo check --workspace

echo "[3/4] cargo test --workspace..."
cargo test --workspace

echo "[4/4] macOS host release build..."
bash scripts/build-macos.sh

echo ""
echo "=== All checks passed ==="
