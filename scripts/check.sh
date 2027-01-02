#!/usr/bin/env bash
# All checks that need no phone: lints, then every test. Works on Linux and macOS.
set -euo pipefail
cd "$(dirname "$0")/.."

if grep -q '^source = ' Cargo.lock; then
    echo "ERROR: a third-party crate was added; this project uses none" >&2
    exit 1
fi
# Style lints change with every Rust release, so only real problems are fatal.
cargo clippy --workspace --all-targets --locked -- -D unused -D clippy::correctness -D clippy::suspicious
# The Mac app's tests call nothing of macOS, so they run on Linux, too. One of
# them runs only there.
cargo test --locked --workspace --exclude sidescreen-android-client
