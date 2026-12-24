#!/usr/bin/env bash
# Install the DMG on a CI Mac and stream from the real app. The recorded
# streams are checked afterwards by verify-macos.sh.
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
cargo build -q --release --locked --example record -p sidescreen-session
export SIDESCREEN_PAIRING_CODE=482915
FAILED=0

stream() { # name, display, app flags...
    local name="$1" display="$2"; shift 2
    echo "=== $name"
    "$APP" --headless "$@" >"$OUT/$name.log" 2>&1 &
    local pid=$!
    sleep 4
    target/release/examples/record 482915 "$OUT/$name.bin" 20 --touch | tee "$OUT/$name.txt" || FAILED=1
    screencapture -x -D "$display" "$OUT/$name-screen.png" || echo "no screenshot"
    kill $pid 2>/dev/null || true; wait $pid 2>/dev/null || true
    cat "$OUT/$name.log"
}
stream main-display 1
stream extra-display 2 --extend

echo "=== window"
"$APP" >"$OUT/window.log" 2>&1 &
PID=$!
sleep 6
kill -0 $PID || { echo "the window app died"; FAILED=1; }
screencapture -x "$OUT/window.png" || true
osascript <<'AS' || true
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
kill $PID 2>/dev/null || true
cat "$OUT/window.log"
if ((FAILED)); then
    echo "=== debugger"
    codesign --force --sign - /tmp/SideScreen.app # without the hardened runtime
    (sleep 25; target/release/examples/record 482915 /tmp/x.bin 45; pkill -f headless) &
    lldb --batch -o "settings set target.process.stop-on-exec false" -o run \
        -k "thread info" -k bt -k "register read" -k "disassemble --pc" -k quit -- "$APP" --headless 2>&1 | tail -80 || true
fi
exit $FAILED
