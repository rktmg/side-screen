#!/usr/bin/env bash
# Install the DMG on a CI Mac and use the real app. The recorded streams are
# checked afterwards by verify-macos.sh.
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT="$PWD/test-output"; mkdir -p "$OUT"
hdiutil attach -quiet -mountpoint /tmp/dmg "$1"
cp -R /tmp/dmg/SideScreen.app /tmp/
hdiutil detach -quiet /tmp/dmg
APP=/tmp/SideScreen.app/Contents/MacOS/SideScreen
sw_vers | tee "$OUT/system.txt"; uname -m | tee -a "$OUT/system.txt"
vtool -show-build "$APP" | grep -E "architecture|minos" | tee -a "$OUT/system.txt"
otool -L "$APP" > "$OUT/linked.txt"
cargo build -q --release --locked --examples -p sidescreen-session
swiftc -O -o /tmp/event-logger scripts/ci/event-logger.swift
swiftc -O -o /tmp/set-mode scripts/ci/set-mode.swift
clang -fobjc-arc -Wno-everything -framework Foundation -framework CoreGraphics \
    -undefined dynamic_lookup -o /tmp/second-display scripts/ci/second-display.m
export SIDESCREEN_PAIRING_CODE=482915
FAILED=0
RESULTS="$OUT/results.txt"
pass() { echo "PASS  $*" | tee -a "$RESULTS"; }
fail() { echo "FAIL  $*" | tee -a "$RESULTS"; FAILED=1; }
skip() { echo "SKIP  $*" | tee -a "$RESULTS"; }

PID=
start_app() { # log name, app flags...
    local log="$OUT/$1.log"; shift
    "$APP" --headless "$@" >"$log" 2>&1 &
    PID=$!
    for _ in $(seq 20); do grep -q "Waiting for a phone" "$log" && break; sleep 0.5; done
    sleep 2
}
stop_app() { kill "$PID" 2>/dev/null || true; wait "$PID" 2>/dev/null || true; }

stream() { # name, display number, app flags...
    local name="$1" display="$2"; shift 2
    echo "=== $name"
    start_app "$name" "$@"
    if target/release/examples/record 482915 "$OUT/$name.bin" 20 --touch | tee "$OUT/$name.txt"; then
        pass "$name streamed: $(tail -1 "$OUT/$name.txt")"
    else
        fail "$name did not stream"
    fi
    screencapture -x -D "$display" "$OUT/$name-screen.png" || fail "no screenshot of display $display"
    stop_app; cat "$OUT/$name.log"
}
stream main-display 1
stream extra-display 2 --extend

echo "=== mouse and keyboard"
/tmp/event-logger >"$OUT/events.txt" 2>&1 &
LOGGER=$!
start_app input
screencapture -x "$OUT/input-window.png" || true
target/release/examples/input 482915 || fail "the input test lost its connection"
sleep 1; stop_app; kill $LOGGER 2>/dev/null || true
cat "$OUT/events.txt"
if python3 scripts/ci/check-events.py "$OUT/events.txt"; then pass "click, double click, drag, scroll and keys"; else fail "mouse or keyboard"; fi

echo "=== second monitor, then unplugging it while it is streamed"
/tmp/second-display >"$OUT/second.txt" 2>&1 &
SECOND=$!
sleep 3
ID=$(head -1 "$OUT/second.txt")
start_app second-monitor --display "$ID"
target/release/examples/record 482915 "$OUT/second-monitor.bin" 40 >"$OUT/second-monitor.txt" &
RECORD=$!
# CI Macs without a GPU need several seconds until the first picture.
sleep 12; screencapture -x -D 2 "$OUT/second-monitor-screen.png" || true
kill $SECOND 2>/dev/null || true
if wait $RECORD; then :; else fail "unplugging the monitor ended the session"; fi
stop_app; cat "$OUT/second-monitor.txt" "$OUT/second-monitor.log"
if head -2 "$OUT/second-monitor.txt" | grep -q "video 1600x900"; then pass "streamed the chosen monitor"; else fail "did not stream the chosen monitor"; fi
if [[ $(grep -c "^video " "$OUT/second-monitor.txt") -ge 2 ]]; then pass "fell back to the main display"; else fail "no fallback after unplugging"; fi

echo "=== resolution change while streaming"
start_app resolution
target/release/examples/record 482915 "$OUT/resolution.bin" 20 >"$OUT/resolution.txt" &
RECORD=$!
sleep 5
if /tmp/set-mode | tee "$OUT/set-mode.txt"; then CHANGED=1; else CHANGED=0; fi
wait $RECORD || fail "changing the resolution ended the session"
stop_app; cat "$OUT/resolution.txt" "$OUT/resolution.log"
if [[ $CHANGED == 0 ]]; then
    skip "resolution change: $(cat "$OUT/set-mode.txt")"
elif [[ $(grep -oE "^video [0-9x]+" "$OUT/resolution.txt" | sort -u | wc -l) -ge 2 ]]; then
    pass "the stream followed the new resolution"
else
    fail "the stream did not follow the new resolution"
fi

echo "=== USB only: adb reports a phone over Wi-Fi"
cat >/tmp/fake-adb <<'SH'
#!/bin/sh
echo "$*" >> /tmp/fake-adb-calls
[ "$1" = devices ] && printf 'List of devices attached\n192.168.1.23:5555 device product:x model:Wifi_Phone device:d transport_id:1\n'
[ "$4" = --list ] && echo "host-1 tcp:54321 tcp:54321"
exit 0
SH
chmod +x /tmp/fake-adb; rm -f /tmp/fake-adb-calls
SIDESCREEN_ADB=/tmp/fake-adb start_app wifi
stop_app; cat "$OUT/wifi.log"; cp /tmp/fake-adb-calls "$OUT/wifi-adb-calls.txt"; cat "$OUT/wifi-adb-calls.txt"
if grep -q "reverse tcp:" "$OUT/wifi-adb-calls.txt"; then fail "a Wi-Fi phone got a tunnel"; else pass "a Wi-Fi phone gets no tunnel"; fi
if grep -q -- "reverse --remove tcp:54321" "$OUT/wifi-adb-calls.txt"; then pass "its old tunnel is removed"; else fail "its old tunnel stayed"; fi

echo "=== window"
"$APP" >"$OUT/window.log" 2>&1 &
PID=$!
sleep 6
if kill -0 $PID; then pass "the window app keeps running"; else fail "the window app died"; fi
screencapture -x "$OUT/window.png" || fail "no screenshot of the window"
osascript <<'AS' | tee "$OUT/window.txt" || true
tell application "System Events" to tell process "SideScreen"
    set out to ""
    repeat with e in (UI elements of window 1)
        set v to ""
        try
            set v to value of e as text
        end try
        set {x, y} to position of e
        set {w, h} to size of e
        set out to out & role of e & " " & x & "," & y & " " & w & "x" & h & " " & v & linefeed
    end repeat
    return out
end tell
AS
stop_app; cat "$OUT/window.log"
echo "=== results"; cat "$RESULTS"
exit $FAILED
