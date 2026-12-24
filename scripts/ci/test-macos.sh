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

stream() { # name, app flags...
    local name="$1"; shift
    echo "=== $name"
    "$APP" --headless "$@" >"$OUT/$name.log" 2>&1 &
    local pid=$!
    sleep 4
    target/release/examples/record 482915 "$OUT/$name.bin" 6 --touch | tee "$OUT/$name.txt" || FAILED=1
    kill $pid 2>/dev/null || true; wait $pid 2>/dev/null || true
    cat "$OUT/$name.log"
    ffmpeg -v error -y -i "$OUT/$name.bin" -vf "select=gte(n\,60)" -frames:v 1 "$OUT/$name.png" || FAILED=1
    ffprobe -v error -count_frames -show_entries stream=codec_name,width,height,nb_read_frames -of default=nk=0 "$OUT/$name.bin" || FAILED=1
}
stream main-display
stream extra-display --extend

echo "=== window"
"$APP" >"$OUT/window.log" 2>&1 &
PID=$!
sleep 6
kill -0 $PID || { echo "the window app died"; FAILED=1; }
screencapture -x "$OUT/window.png" || true
kill $PID 2>/dev/null || true
cat "$OUT/window.log"
exit $FAILED
