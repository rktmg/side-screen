#!/usr/bin/env bash
# Decode the streams recorded by test-macos.sh and compare them with the real
# screenshots. Usage: verify-macos.sh <directory>
set -euo pipefail
cd "$1"
FAILED=0
for name in main-display extra-display; do
    ffprobe -v error -count_frames -show_entries stream=codec_name,width,height,nb_read_frames -of csv=p=0 "$name.bin"
    ffmpeg -v error -y -i "$name.bin" -update 1 "$name.png" # keeps the last picture
    s=$(ffmpeg -hide_banner -i "$name.png" -i "$name-screen.png" -lavfi \
        "[0]scale=960:540,format=yuv420p[a];[1]scale=960:540,format=yuv420p[b];[a][b]ssim" -f null - 2>&1 | grep -oE 'All:[0-9.]+' | cut -d: -f2) || true
    echo "similarity of $name with a real screenshot: ${s:-none}"
    awk "BEGIN{exit !(${s:-0} > 0.95)}" || { echo "FAIL: $name"; FAILED=1; }
done
exit $FAILED
