#!/usr/bin/env bash
# Generate Cargo.lock. Run this before committing or distributing.
# Requires Rust toolchain to be installed.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
echo "Generating Cargo.lock..."
cargo generate-lockfile
echo "Cargo.lock generated: $(wc -l < Cargo.lock) lines"
