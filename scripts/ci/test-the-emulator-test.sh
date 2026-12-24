#!/usr/bin/env bash
# Tests test-android.sh on Linux: does it pass a working app on a difficult
# phone, and does it say clearly what is wrong otherwise? Runs the real script
# and the real app code; `adb` and the emulator are stand-ins, see
# fake-android/emulator.py. Says nothing about a real Android.
#
#     scripts/ci/fake-android/run.sh      # builds what is needed here
#     scripts/ci/test-the-emulator-test.sh [trouble...]
set -euo pipefail
cd "$(dirname "$0")/../.."
BUILT="$PWD/target/fake-android"
APP="$BUILT/release/libsidescreen_android_client.so"
[[ -x "$BUILT/phone" && -e "$APP" ]] || { echo "first run scripts/ci/fake-android/run.sh"; exit 1; }
TMP=$(mktemp -d); FAILURES=0; SERVER=""
trap '[[ -z "$SERVER" ]] || kill "$SERVER" 2>/dev/null; rm -rf "$TMP"' EXIT
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export FAKE_EMULATOR="$TMP/socket" ANDROID_HOME="$TMP/sdk" HOME="$TMP/home"
BIN="$ANDROID_HOME/cmdline-tools/latest/bin"
mkdir -p "$BIN" "$ANDROID_HOME/platform-tools" "$ANDROID_HOME/emulator" "$HOME"
install -m 755 scripts/ci/fake-android/emulator.py "$ANDROID_HOME/platform-tools/adb"
for tool in sdkmanager avdmanager; do printf '#!/bin/sh\nread -r _\n' >"$BIN/$tool"; done
printf '#!/bin/sh\nexit 0\n' >"$BIN/sudo"
printf '#!/bin/sh\nexec sleep 100000\n' >"$ANDROID_HOME/emulator/emulator"
chmod +x "$BIN"/* "$ANDROID_HOME/emulator/emulator"
export PATH="$BIN:$PATH"

check() { if "${@:2}"; then echo "PASS  $NAME: $1"; else echo "FAIL  $NAME: $1"; FAILURES=$((FAILURES + 1)); fi; }
says() { grep -qE -- "$1" "$RESULT/results.txt"; }
not() { ! "$@"; }
count() { [[ $(grep -c "^$1: " "$RESULT/results.txt") == "$2" ]]; }

run() { # trouble, wanted exit code
    NAME="$1"; RESULT="$PWD/test-output"; rm -rf "$RESULT" /tmp/test-mac "$FAKE_EMULATOR" "$TMP/phone"
    mkdir "$TMP/phone"
    python3 scripts/ci/fake-android/emulator.py serve "$TMP/phone" "$BUILT/phone" "$APP" 28 "$NAME" >"$TMP/server.txt" 2>&1 &
    SERVER=$!
    local code=0
    bash scripts/ci/test-android.sh none.apk 28 >"$TMP/log.txt" 2>&1 || code=$?
    pkill -9 -P "$SERVER" || true; kill "$SERVER" 2>/dev/null || true; wait "$SERVER" 2>/dev/null || true; SERVER=""
    pkill -f "release/examples/replay /tmp/test-mac" || true
    cp "$TMP/log.txt" "$RESULT/log.txt"
    check "ends with $2" test "$code" == "$2"
    check "saved the last log" test -s "$RESULT/final-logcat.txt" -o "$NAME" == "lost emulator"
    [[ -s "$TMP/server.txt" ]] && { echo "the stand-in complained:"; cat "$TMP/server.txt"; FAILURES=$((FAILURES + 1)); }
    if [[ "$code" != "$2" ]]; then tail -40 "$RESULT/log.txt"; fi
}

PASSES=13 # checks of test-android.sh that end with PASS
ALL=("nothing" "tiny window" "bars at first" "bars come back" "stuck window" "lost emulator")
(($# == 0)) || ALL=("$@")
for trouble in "${ALL[@]}"; do
    case "$trouble" in
    # These sort themselves out, as on the emulators of API 35 and 28.
    nothing | "tiny window" | "bars at first" | "bars come back")
        run "$trouble" 0
        check "no failure" count FAIL 0
        check "all $PASSES checks ran" count PASS $PASSES
        ;;
    # The app never gets a usable window after a cold start.
    "stuck window")
        run "$trouble" 1
        check "says what is wrong" says "FAIL: the window did not get a valid and steady size within 90s: the app says 1x1, the screen is 2400x1080"
        check "the cold starts themselves passed" says "PASS: 15 of 15 cold starts"
        check "the other checks still ran" says "PASS: a deliberate crash is detected"
        check "kept the logs of the cold starts" grep -q "SideScreen: Window 1x1" "$RESULT/logcat-cold-starts.txt"
        ;;
    # adb stops answering in the middle.
    "lost emulator")
        run "$trouble" 1
        check "says where it stopped" says "FAIL: the test stopped early, during '15 cold starts"
        check "says why" says "FAIL: the emulator no longer answers"
        check "does not claim success" not says "PASS: 15 of 15"
        ;;
    esac
done
echo "$FAILURES failures"
((FAILURES == 0))
