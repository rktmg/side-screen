#!/usr/bin/env bash
# Install the DMG on a CI Mac and use the real app. The recorded streams are
# checked afterwards by verify-macos.sh.
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT="$PWD/test-output"; mkdir -p "$OUT"
hdiutil attach -quiet -mountpoint /tmp/dmg "$1"
cp -R /tmp/dmg/SideScreen.app /tmp/
if [[ -f /tmp/dmg/SideScreen.app/Contents/Resources/SideScreen.apk ]]; then
    echo "the phone app is inside: $(shasum -a 256 /tmp/dmg/SideScreen.app/Contents/Resources/SideScreen.apk)"
fi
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
# The apps' files for this test, and a test phone that this Mac trusts already.
# Getting to know a new phone is tested further below, with the real window.
export SIDESCREEN_DATA_DIR=/tmp/sidescreen-mac SIDESCREEN_PHONE_DIR=/tmp/sidescreen-phone
rm -rf "$SIDESCREEN_DATA_DIR" "$SIDESCREEN_PHONE_DIR"
target/release/examples/trust "$SIDESCREEN_DATA_DIR" "$SIDESCREEN_PHONE_DIR"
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
    if target/release/examples/record "$OUT/$name.bin" 20 --touch | tee "$OUT/$name.txt"; then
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
target/release/examples/input || fail "the input test lost its connection"
sleep 1; stop_app; kill $LOGGER 2>/dev/null || true
cat "$OUT/events.txt"
if python3 scripts/ci/check-events.py "$OUT/events.txt"; then pass "click, double click, drag, scroll and keys"; else fail "mouse or keyboard"; fi

echo "=== second monitor, then unplugging it while it is streamed"
/tmp/second-display >"$OUT/second.txt" 2>&1 &
SECOND=$!
sleep 3
ID=$(head -1 "$OUT/second.txt")
start_app second-monitor --display "$ID"
target/release/examples/record "$OUT/second-monitor.bin" 40 >"$OUT/second-monitor.txt" &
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
target/release/examples/record "$OUT/resolution.bin" 20 >"$OUT/resolution.txt" &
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
python3 scripts/ci/fake-adb-server.py 5999 >"$OUT/wifi-adb-calls.txt" &
ADB=$!
sleep 1
ANDROID_ADB_SERVER_PORT=5999 start_app wifi
sleep 3; stop_app; kill $ADB; cat "$OUT/wifi.log" "$OUT/wifi-adb-calls.txt"
if grep -q "reverse:forward" "$OUT/wifi-adb-calls.txt"; then fail "a Wi-Fi phone got a tunnel"; else pass "a Wi-Fi phone gets no tunnel"; fi
if grep -q "reverse:killforward:tcp:54321" "$OUT/wifi-adb-calls.txt"; then pass "its old tunnel is removed"; else fail "its old tunnel stayed"; fi

echo "=== starting adb"
ADB_PROGRAM="$HOME/Library/Android/sdk/platform-tools/adb"
if [[ -x "$ADB_PROGRAM" ]] && codesign -dv "$ADB_PROGRAM" 2>&1 | tee "$OUT/adb-signature.txt" | grep -q "TeamIdentifier=EQHXZ8M8AV"; then
    "$ADB_PROGRAM" kill-server 2>/dev/null || true
    mkdir -p "$HOME/Downloads/platform-tools" /tmp/planted
    printf '#!/bin/sh\ntouch /tmp/planted/ran\n' | tee "$HOME/Downloads/platform-tools/adb" >/tmp/planted/adb
    chmod +x "$HOME/Downloads/platform-tools/adb" /tmp/planted/adb
    PATH="/tmp/planted:$PATH" SIDESCREEN_ADB=/tmp/planted/adb ANDROID_HOME=/tmp/planted start_app adb
    sleep 5
    if [[ -e /tmp/planted/ran ]]; then fail "a planted adb was started"; else pass "planted programs are ignored"; fi
    if SERVER="$(pgrep -f "adb.*fork-server" | head -1)"; then
        pass "Google's adb was started"
        # Whose permissions it has.
        sudo launchctl procinfo "$SERVER" 2>/dev/null | grep "responsible path" | tee "$OUT/adb-responsible.txt" || true
        if grep -q "SideScreen" "$OUT/adb-responsible.txt"; then fail "adb has SideScreen's permissions"
        elif [[ -s "$OUT/adb-responsible.txt" ]]; then pass "adb does not have SideScreen's permissions"
        else skip "macOS does not say whose permissions adb has"; fi
    else
        fail "adb was not started"
    fi
    stop_app; cat "$OUT/adb.log"; rm -rf "$HOME/Downloads/platform-tools"
else
    skip "starting adb: no adb signed by Google here"
fi

# Everything in the app's windows, as a screen reader sees it.
windows() {
    osascript <<'AS' || true
tell application "System Events" to tell process "SideScreen"
    set out to ""
    repeat with w in windows
        set out to out & "WINDOW " & (name of w) & linefeed
        repeat with e in (UI elements of w)
            set v to ""
            try
                set v to value of e as text
            end try
            set n to ""
            try
                set n to name of e as text
            end try
            set {x, y} to position of e
            set {w1, h1} to size of e
            set out to out & role of e & " " & x & "," & y & " " & w1 & "x" & h1 & " " & n & " | " & v & linefeed
        end repeat
    end repeat
    return out
end tell
AS
}
count_windows() { osascript -e 'tell application "System Events" to tell process "SideScreen" to count windows' 2>/dev/null || echo "?"; }

echo "=== window and menu bar"
"$APP" >"$OUT/window.log" 2>&1 &
PID=$!
sleep 6
if kill -0 $PID; then pass "the window app runs"; else fail "the window app died"; fi
screencapture -x "$OUT/window.png" || fail "no screenshot of the window"
windows | tee "$OUT/window.txt"
if grep -q "$(scutil --get ComputerName)" "$OUT/window.txt"; then pass "the window shows this Mac's name"; else fail "the Mac's name is missing"; fi
MENU='tell application "System Events" to tell process "SideScreen" to'
osascript -e "$MENU click menu bar item 1 of menu bar 2" >/dev/null 2>&1 &
sleep 2; screencapture -x "$OUT/menu.png" || true
osascript -e "$MENU get name of menu items of menu 1 of menu bar item 1 of menu bar 2" | tee "$OUT/menu.txt" || true
osascript -e 'tell application "System Events" to key code 53' || true
if grep -q "Quit SideScreen" "$OUT/menu.txt"; then pass "the menu bar has its menu"; else fail "no menu in the menu bar"; fi
osascript -e "$MENU click (first button of window 1 whose subrole is \"AXCloseButton\")" >/dev/null || true
sleep 2
if kill -0 $PID && [[ "$(count_windows)" == 0 ]]; then pass "closing the window does not end the app"; else fail "after closing: $(count_windows) windows"; fi

echo "=== a second copy"
"$APP" >"$OUT/second-copy.log" 2>&1 &
SECOND_COPY=$!
sleep 3
if kill -0 $SECOND_COPY 2>/dev/null; then fail "two copies run"; kill $SECOND_COPY; else pass "a second copy ends"; fi
if [[ "$(count_windows)" == 1 ]]; then pass "and the first one shows its window"; else fail "the first copy shows $(count_windows) windows"; fi
cat "$OUT/second-copy.log"
osascript -e "$MENU click (first button of window 1 whose subrole is \"AXCloseButton\")" >/dev/null || true

echo "=== a new phone"
SIDESCREEN_PHONE_DIR=/tmp/new-phone target/release/examples/newcomer >"$OUT/newcomer.txt" 2>&1 &
PHONE=$!
sleep 4; screencapture -x "$OUT/approval.png" || true
windows | tee "$OUT/approval.txt"
NUMBER="$(sed -n 's/^NUMBER \([0-9]*\)$/\1/p' "$OUT/newcomer.txt")"
if [[ -n "$NUMBER" ]] && grep -q "${NUMBER:0:3} ${NUMBER:3}" "$OUT/approval.txt"; then pass "both show the number $NUMBER"; else fail "the numbers differ"; fi
if grep -q TRUSTED "$OUT/newcomer.txt"; then fail "trusted before anyone allowed it"; fi
osascript -e "$MENU click button \"Allow\" of window 1" >/dev/null || true
sleep 3; kill $PHONE 2>/dev/null || true; cat "$OUT/newcomer.txt"
if grep -q TRUSTED "$OUT/newcomer.txt"; then pass "allowed with a click on the Mac"; else fail "Allow had no effect"; fi
stop_app; cat "$OUT/window.log"

echo "=== start at login"
if sudo -n cp -R /tmp/SideScreen.app /Applications/; then
    INSTALLED=/Applications/SideScreen.app/Contents/MacOS/SideScreen
    AGENT="$HOME/Library/LaunchAgents/com.sidescreen.host.login.plist"
    "$INSTALLED" --background >"$OUT/login.log" 2>&1 & PID=$!
    sleep 4
    [[ "$(count_windows)" == 0 ]] && pass "starts without a window in the background" || fail "a window in the background"
    stop_app; cat "$OUT/login.log"
    if plutil -lint "$AGENT" && cp "$AGENT" "$OUT/login.plist"; then pass "is registered for login"; else fail "no launch agent"; fi
    launchctl bootstrap "gui/$(id -u)" "$AGENT" || true
    sleep 4
    if pgrep -f "$INSTALLED --background" >/dev/null; then pass "macOS starts it from there"; else fail "macOS did not start it"; fi
    launchctl bootout "gui/$(id -u)" "$AGENT" 2>/dev/null || true
    rm -f "$AGENT"
else
    skip "start at login: cannot write to /Applications"
fi
echo "=== results"; cat "$RESULTS"
exit $FAILED
