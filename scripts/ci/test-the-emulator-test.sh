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
TMP=$(mktemp -d); FAILURES=0; BAD=0; SERVER=""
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

check() { if "${@:2}"; then echo "PASS  $NAME: $1"; else echo "FAIL  $NAME: $1"; FAILURES=$((FAILURES + 1)); BAD=1; fi; }
says() { grep -qE -- "$1" "$RESULT/results.txt"; }
not() { ! "$@"; }
count() { [[ $(grep -c "^$1: " "$RESULT/results.txt") == "$2" ]]; }

run() { # trouble, wanted exit code, API
    local api="${3:-28}"
    NAME="$1"; RESULT="$PWD/test-output"; rm -rf "$RESULT" /tmp/test-mac "$FAKE_EMULATOR" "$TMP/phone"
    mkdir "$TMP/phone"
    python3 scripts/ci/fake-android/emulator.py serve "$TMP/phone" "$BUILT/phone" "$APP" "$api" "$NAME" >"$TMP/server.txt" 2>&1 &
    SERVER=$!
    local code=0
    bash scripts/ci/test-android.sh none.apk "$api" >"$TMP/log.txt" 2>&1 || code=$?
    pkill -9 -P "$SERVER" || true; kill "$SERVER" 2>/dev/null || true; wait "$SERVER" 2>/dev/null || true; SERVER=""
    pkill -f "release/examples/replay /tmp/test-mac" || true
    cp "$TMP/log.txt" "$RESULT/log.txt"
    check "ends with $2" test "$code" == "$2"
    case "$NAME" in
    "lost emulator" | "no way back" | "no second start") ;; # no adb, or an empty log
    *) check "saved the last log" test -s "$RESULT/final-logcat.txt" ;;
    esac
    if [[ -s "$TMP/server.txt" ]]; then cat "$TMP/server.txt"; fi
    check "nothing that the stand-in does not know" test ! -s "$TMP/server.txt"
}

# `settle` alone, with an `adb` that says what $SAYS prints, given the number of
# the call, after $DELAY seconds. Short limits, so that this is quick.
settles() { # name, wanted result, delay, what adb says, limits...
    NAME="settle: $1"; local wanted="$2" delay="$3" says="$4" code=0; shift 4
    RESULT="$TMP/settle"; rm -rf "$RESULT"; mkdir -p "$RESULT/bin"
    cat >"$RESULT/bin/adb" <<END
#!/usr/bin/env bash
[[ "\$*" == *logcat*displays ]] || exit 0
echo >>"$RESULT/calls"; n=\$(wc -l <"$RESULT/calls"); sleep $delay
window() { echo "I SideScreen: Display density 2.625 text 1 insets [0.0, 0.0, 0.0, 0.0] screen reader false"; echo "I SideScreen: Window \$1"; echo "  init=1080x2400 420dpi cur=\$2 app=1080x2274"; }
$says
END
    chmod +x "$RESULT/bin/adb"
    (
        set -Eeuo pipefail
        export PATH="$RESULT/bin:$PATH" OUT="$RESULT" RESULTS="$RESULT/results.txt"
        source scripts/ci/emulator.sh
        settle "$@"
        [[ "$FAILED $W $H" == "0 2400 1080" ]]
    ) >"$RESULT/log.txt" 2>&1 || code=$?
    check "returns $wanted after $(wc -l <"$RESULT/calls") readings" test "$code" == "$wanted"
    if ((wanted)); then check "one clear failure" count FAIL 1; else check "no failure" test ! -e "$RESULT/results.txt"; fi
}
test_settle() {
    local good='window 2400x1080 2400x1080'
    settles "at once" 0 0 "$good" 5 20
    check "three readings" test "$(wc -l <"$RESULT/calls")" == 3
    settles "1x1 at first" 0 0 "((n > 4)) && $good || window 1x1 2400x1080" 5 20
    check "three good readings" test "$(wc -l <"$RESULT/calls")" == 7
    settles "a jump starts the count again" 0 0 "((n == 3)) && window 2274x1080 2400x1080 || $good" 5 20
    check "three good readings in a row" test "$(wc -l <"$RESULT/calls")" == 6
    settles "adb fails now and then" 0 0 "((n != 2)) || exit 1; $good" 5 20
    check "three good readings in a row" test "$(wc -l <"$RESULT/calls")" == 5
    # Three readings take longer than the first limit, as in the CI.
    settles "slow answers" 0 3 "$good" 5 20
    settles "slow answers and 1x1 at first" 0 2 "((n > 2)) && $good || window 1x1 2400x1080" 5 20
    settles "too slow" 1 5 "$good" 5 12
    check "says why" says "FAIL: no valid and steady window after 1[5-8]s and 3 readings \(0 without an answer\): 2400x1080 was steady, but only after the limit of 12s"
    settles "always 1x1" 1 0 "window 1x1 2400x1080" 5 20
    check "says why" says "readings \(0 without an answer\): the app says 1x1, the screen is 2400x1080"
    check "keeps the readings" says "  reading after [0-9]+s: 1 1 2400x1080 2.625 1 0.0 0.0 0.0 0.0"
    settles "slow and always 1x1" 1 3 "window 1x1 2400x1080" 5 12
    check "says why" says "the app says 1x1, the screen is 2400x1080"
    settles "always without the bar" 1 0 "window 2274x1080 2400x1080" 5 20
    check "says why" says "the app says 2274x1080, but the screen is 2400x1080"
    settles "never steady" 1 0 "((n % 2)) && $good || window 1080x2400 1080x2400" 5 20
    check "says why" says "but only 1 readings in a row"
    settles "no window yet" 1 0 "echo '  init=1080x2400 cur=2400x1080 app=1'" 5 20
    check "says why" says "the app says 0x0, the screen is 2400x1080"
    settles "adb never answers" 1 0 "exit 1" 5 20
    check "says why" says "readings \(1[01] without an answer\): adb did not answer"
}

PASSES=17 # checks of test-android.sh that end with PASS
ALL=("settle" "nothing" "slow emulator" "tiny window" "bars at first" "bars come back" "stuck window" "lost emulator" "Android 10" "Android 15" "no root" "no way back" "no second start" "connection error")
(($# == 0)) || ALL=("$@")
for trouble in "${ALL[@]}"; do
    case "$trouble" in
    settle) test_settle ;;
    # These sort themselves out, as on the emulators of API 35 and 28.
    nothing | "slow emulator" | "tiny window" | "bars at first" | "bars come back")
        run "$trouble" 0
        check "no failure" count FAIL 0
        check "all $PASSES checks ran" count PASS $PASSES
        ;;
    # The app never gets a usable window after a cold start.
    "stuck window")
        run "$trouble" 1
        check "says what is wrong" says "FAIL: no valid and steady window after 9[0-9]s and [0-9]+ readings .*: the app says 1x1, the screen is 2400x1080"
        check "the cold starts themselves passed" says "PASS: 15 of 15 cold starts"
        check "the other checks still ran" says "PASS: a deliberate crash is detected"
        check "kept the logs of the cold starts" grep -q "SideScreen: Window 1x1" "$RESULT/logcat-cold-starts.txt"
        ;;
    "Android 10")
        run "$trouble" 0 29
        check "no failure" count FAIL 0
        check "all $PASSES checks ran" count PASS $PASSES
        ;;
    # Newer ones never take the flags away: two checks less, and it says so.
    "Android 15")
        run "$trouble" 0 35
        check "no failure" count FAIL 0
        check "the other checks ran" count PASS $((PASSES - 2))
        check "says what it left out" says "SKIP: Android showing the bars by itself"
        ;;
    # Trouble with `adb root`, always after the 15 cold starts.
    "no root" | "no way back" | "no second start")
        run "$trouble" 1
        case "$trouble" in
        "no root") check "says why" says "FAIL: this emulator allows no root: adbd cannot run as root" ;;
        "no way back") check "says why" says "FAIL: adb did not come back as root within 120s \(user: no answer; 'adb root' said: restarting adbd as root\)" ;;
        "no second start") check "says why" says "FAIL: the app did not start again \(process before: [0-9]+, now: none\)" ;;
        esac
        check "says where it stopped" says "FAIL: the test stopped early, during 'adb as root'"
        check "claims nothing about the bar" not says "PASS: .*Android (has shown|shows) the bars"
        check "kept the log from before" grep -q "SideScreen: Found Test Mac" "$RESULT/logcat-before-root.txt"
        check "kept what adb said" test -s "$RESULT/adb-root.txt"
        ;;
    # The connection breaks later, and `adb root` is not the reason.
    "connection error")
        run "$trouble" 1
        check "notices it" says "FAIL: a connection error that this test did not cause, after the app started again: .*Session: Connection lost"
        ;;
    # adb stops answering in the middle.
    "lost emulator")
        run "$trouble" 1
        check "says where it stopped" says "FAIL: the test stopped early, during '15 cold starts"
        check "says why" says "FAIL: the emulator no longer answers"
        check "does not claim success" not says "PASS: 15 of 15"
        ;;
    esac
    if ((BAD)); then echo "--- the end of the log"; tail -40 "$RESULT/log.txt"; BAD=0; fi
done
echo "$FAILURES failures"
((FAILURES == 0))
