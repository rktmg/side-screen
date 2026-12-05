#!/usr/bin/env bash
# Quick project health check — runs on any platform.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
echo "=== SideScreen project check ==="
cargo fmt --all -- --check && echo "fmt: OK"
cargo check --workspace         && echo "check: OK"
cargo test --workspace          && echo "tests: OK"
echo "=== All checks passed ==="
