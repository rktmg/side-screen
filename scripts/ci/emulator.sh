# The parts of test-android.sh that judge what the phone shows. To be sourced;
# expects $OUT and $RESULTS. test-the-emulator-test.sh tests them.
# shellcheck shell=bash

FAILED=0
record() { echo "$*" | tee -a "$RESULTS"; }
pass() { record "PASS: $*"; }
fail() { record "FAIL: $*"; FAILED=1; }
skip() { record "SKIP: $*"; }

# Is the first number greater? Anything that is not a number is not.
above() { awk -v a="$1" -v b="$2" 'BEGIN { exit !(a ~ /^[0-9]+(\.[0-9]+)?$/ && a + 0 > b + 0) }'; }

shot() { timeout 30 adb exec-out screencap -p >"$OUT/$1.png" || echo "no screenshot $1"; }

# How alike two pictures are, from 0 to 1, or "none" if they cannot be
# compared, for example because their sizes differ. Never ends the script.
similarity() {
    local s
    s=$(ffmpeg -hide_banner -i "$1" -i "$2" -lavfi "[0]format=rgb24[a];[1]format=rgb24[b];[a][b]ssim" -f null - 2>&1 |
        grep -oE 'All:[0-9.]+' | cut -d: -f2) || true
    echo "${s:-none}"
}

# What the app last said about its window: width, height, density, text size
# and the four edges that the camera takes. Nothing if it has not said it yet.
app_window() {
    local log size metrics
    log=$(timeout 20 adb logcat -d -s SideScreen) || true
    size=$(grep -oE "Window (is now )?[0-9]+x[0-9]+" <<<"$log" | tail -1 | grep -oE '[0-9]+' | xargs) || true
    metrics=$(grep "Display density" <<<"$log" | tail -1 | sed -E 's/.*density ([0-9.]+) text ([0-9.]+) insets \[([^]]*)\].*/\1 \2 \3/; s/,//g') || true
    [[ -z "$size" || -z "$metrics" ]] || echo "$size $metrics"
}

# The size of the whole screen as it is turned now, such as 2400x1080.
screen_size() { timeout 20 adb shell dumpsys window displays | tr -d '\r' | grep -oE ' cur=[0-9]+x[0-9]+' | head -1 | cut -d= -f2 || true; }

# Wait until the app's window covers the screen and has stopped changing. A
# window can be 1x1 at first, or lack the space of the bars that are about to
# go away; a picture made for that size could never match. Sets W and H.
settle() { # [seconds]
    local limit=${1:-60} end=$((SECONDS + ${1:-60})) now last="" screen="" steady=0
    while ((SECONDS < end)); do
        now=$(app_window); screen=$(screen_size)
        read -r W H _ <<<"${now:-0 0}"
        if ((W >= 100 && H >= 100)) && [[ "${W}x$H" == "$screen" && "$now" == "$last" ]]; then
            if ((++steady >= 2)); then APP_WINDOW=$now; return 0; fi
        else
            steady=0
        fi
        last=$now
        sleep 0.5
    done
    fail "the window did not get a valid and steady size within ${limit}s: the app says ${W}x$H, the screen is ${screen:-unknown}"
    return 1
}

# Draw what the app should show now, for its window and the phone's settings.
prepare() { # [seconds]
    settle "${1:-60}" || return 1
    local d f i
    read -r _ _ d f i <<<"$APP_WINDOW"
    echo "window ${W}x$H density $d text $f insets $i"
    mkdir -p "$OUT/expected"
    # shellcheck disable=SC2086
    target/release/examples/render "$OUT/font.ttf" "$OUT/expected" $W $H $d $f $i
}

# Which window has the focus, e.g. a system dialog in front of the app, and
# which system bars Android wants to hide (bit 2 is the navigation bar).
in_front() {
    record "in front: $(timeout 20 adb shell dumpsys window | tr -d '\r' | grep -E "mCurrentFocus|mFocusedWindow|mLastSystemUiFlags" | sort -u | xargs -0 || true)"
}

# The screenshot must match what the UI code draws on this computer.
same_screen() { # screenshot, expected, minimum similarity
    local s; s=$(similarity "$OUT/$1.png" "$OUT/expected/$2.ppm")
    record "similarity $1 / $2: $s"
    above "$s" "$3" || fail "$1 does not look like $2"
}

# The app fills the screen again: a navigation bar would be in the picture.
bars_stay_away() { # name of the screenshot, after what
    local before=$FAILED
    FAILED=0
    wait_screen "$1" available
    if ((FAILED)); then fail "the screen is not filled $2"; else pass "the screen is filled $2"; FAILED=$before; fi
}

# Make Android 9 or 10 take the flags for hiding the bars away from the app.
# The window manager does that whenever the system UI, which has just reported
# hidden bars, reports visible ones; here both reports come from this script.
# The numbers are the place of statusBarVisibilityChanged in IWindowManager.
show_the_bars() { # API; needs root
    local call
    case $1 in
    28) call="66" ;;
    29) call="59 i32 0" ;; # the first argument is the display
    *) return 1 ;;
    esac
    for flags in 6 0; do adb shell service call window $call i32 $flags; done
}

# Slow emulators need time: poll until the expected screen is there.
wait_screen() { # name, expected
    for _ in $(seq 20); do
        shot "$1"
        above "$(similarity "$OUT/$1.png" "$OUT/expected/$2.ppm")" 0.99 && return
        sleep 1
    done
    fail "$1: '$2' never appeared"
    same_screen "$1" "$2" 0.99
    python3 scripts/ci/where-different.py "$OUT/$1.png" "$OUT/expected/$2.ppm" || true
    in_front
}
