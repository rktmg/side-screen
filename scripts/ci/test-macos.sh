#!/usr/bin/env bash
# Install the DMG on a CI Mac, stream from the real app and decode the result.
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT="$PWD/test-output"; mkdir -p "$OUT"
hdiutil attach -quiet -mountpoint /tmp/dmg "$1"
cp -R /tmp/dmg/SideScreen.app /tmp/
hdiutil detach -quiet /tmp/dmg
APP=/tmp/SideScreen.app/Contents/MacOS/SideScreen
sw_vers | tee "$OUT/system.txt"; uname -m | tee -a "$OUT/system.txt"
otool -L "$APP" | tee "$OUT/linked.txt"
cargo build -q --release --locked --example record -p sidescreen-session
export SIDESCREEN_PAIRING_CODE=482915
FAILED=0

# Compare a decoded frame with the system's own screenshot of that display.
compare() { # name, display number
    screencapture -x -D "$2" "$OUT/$1-screen.png" || return 0
    local s; s=$(ffmpeg -hide_banner -i "$OUT/$1.png" -i "$OUT/$1-screen.png" -lavfi \
        "[0]scale=960:540,format=yuv420p[a];[1]scale=960:540,format=yuv420p[b];[a][b]ssim" -f null - 2>&1 | grep -oE 'All:[0-9.]+' | cut -d: -f2)
    echo "similarity of $1 with a real screenshot: ${s:-none}"
    awk "BEGIN{exit !(${s:-0} >= 0.8)}" || { echo "FAIL: $1 looks wrong"; FAILED=1; }
}

stream() { # name, display, app flags...
    local name="$1" display="$2"; shift 2
    echo "=== $name"
    "$APP" --headless "$@" >"$OUT/$name.log" 2>&1 &
    local pid=$!
    sleep 4
    target/release/examples/record 482915 "$OUT/$name.bin" 6 --touch | tee "$OUT/$name.txt" || FAILED=1
    ffmpeg -v error -y -i "$OUT/$name.bin" -vf "select=gte(n\,60)" -frames:v 1 "$OUT/$name.png" || FAILED=1
    ffprobe -v error -count_frames -show_entries stream=codec_name,width,height,nb_read_frames -of default=nk=0 "$OUT/$name.bin" || FAILED=1
    compare "$name" "$display"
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
exit $FAILED
