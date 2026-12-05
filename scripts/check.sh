#!/usr/bin/env bash
# Run all non-hardware checks. No output truncation. Failures are visible.
# Exit code is non-zero if any check fails.
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

PLATFORM="$(uname -s)"
PASS=0
FAIL=0

run() {
    local name="$1"; shift
    echo ""
    echo "┌─ $name"
    if "$@" 2>&1 | sed 's/^/│ /'; then
        echo "└─ PASS: $name"
        PASS=$((PASS+1))
    else
        local rc=$?
        echo "└─ FAIL: $name (exit $rc)"
        FAIL=$((FAIL+1))
    fi
}

# Platform-independent crates (no macOS SDK or Android NDK required)
PI=( -p sidescreen-protocol -p sidescreen-security -p sidescreen-video
     -p sidescreen-input -p sidescreen-storage -p sidescreen-diagnostics
     -p sidescreen-core -p sidescreen-usb -p sidescreen-display
     -p sidescreen-integration-tests )

echo "=== SideScreen workspace checks (platform: $PLATFORM) ==="
echo "=== $(date -u) ==="

run "cargo fmt --check"      cargo fmt --all -- --check
run "cargo check (platform-independent)" cargo check "${PI[@]}"
run "cargo test  (platform-independent)" cargo test  "${PI[@]}" -- --nocapture

if [[ "$PLATFORM" == "Darwin" ]]; then
    run "cargo check macos-host" cargo check -p sidescreen-macos-host
    run "cargo test  macos-host" cargo test  -p sidescreen-macos-host
fi

run "cargo clippy (platform-independent)" \
    cargo clippy "${PI[@]}" --all-targets -- -D warnings

echo ""
echo "=== Results: PASS=$PASS FAIL=$FAIL ==="
[[ $FAIL -eq 0 ]]
