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

# One look at the window: width and height as the app last reported them, the
# size of the whole screen as it is turned now, density, text size and the four
# edges that the camera takes. One call for everything: while a slow emulator
# shows a video, every answer of adb can take many seconds.
window_reading() {
    local answer size screen metrics
    answer=$(timeout 60 adb shell "logcat -d -s SideScreen; dumpsys window displays" 2>/dev/null | tr -d '\r') || { echo "no answer"; return; }
    size=$(grep -oE "Window (is now )?[0-9]+x[0-9]+" <<<"$answer" | tail -1 | grep -oE '[0-9]+' | xargs) || true
    screen=$(grep -oE ' cur=[0-9]+x[0-9]+' <<<"$answer" | head -1 | cut -d= -f2) || true
    metrics=$(grep "Display density" <<<"$answer" | tail -1 | sed -E 's/.*density ([0-9.]+) text ([0-9.]+) insets \[([^]]*)\].*/\1 \2 \3/; s/,//g') || true
    echo "${size:-0 0} ${screen:-unknown} ${metrics:-unknown}"
}

# Wait until the app's window covers the screen and three readings in a row say
# the same. A window can be 1x1 at first, or lack the space of the bars that are
# about to go away; a picture made for that size could never match.
#
# Gives up after the given time, but not before 10 readings: a slow emulator may
# need the time for few of them. In any case it gives up after the second time.
# That is a failure, also if the readings were fine but too few. Sets W and H.
settle() { # [seconds] [seconds at most]
    local patience=${1:-60} most=${2:-240} begin=$SECONDS took=0 readings=0 silent=0 same=0
    local now last="" screen metrics why
    while :; do
        now=$(window_reading); took=$((SECONDS - begin)); readings=$((readings + 1))
        echo "after ${took}s: $now" >>"$OUT/window-readings.txt"
        read -r W H screen metrics <<<"$now"
        if [[ "$now" == "no answer" ]]; then
            W=0; H=0; same=0; silent=$((silent + 1)); why="adb did not answer"
        elif ((W < 100 || H < 100)); then
            same=0; why="the app says ${W}x$H, the screen is $screen"
        elif [[ "${W}x$H" != "$screen" || "$metrics" == unknown ]]; then
            same=0; why="the app says ${W}x$H, but the screen is $screen"
        else
            if [[ "$now" == "$last" ]]; then same=$((same + 1)); else same=1; fi
            why="${W}x$H fits the screen, but only $same readings in a row said so"
        fi
        last=$now
        if ((took > most)); then ((same < 3)) || why="${W}x$H was steady, but only after the limit of ${most}s"; break; fi
        ((same >= 3)) && { APP_WINDOW="$W $H $metrics"; return 0; }
        ((took >= patience && readings >= 10)) && break
        sleep 0.5
    done
    fail "no valid and steady window after ${took}s and $readings readings ($silent without an answer): $why"
    tail -n "$((readings < 5 ? readings : 5))" "$OUT/window-readings.txt" | sed 's/^/  reading /' | tee -a "$RESULTS"
    timeout 60 adb shell dumpsys window displays >"$OUT/window-problem.txt" 2>&1 || true
    in_front
    return 1
}

# Draw what the app should show now, for its window and the phone's settings.
draw_expected() { # after `settle`
    local d f i
    read -r _ _ d f i <<<"$APP_WINDOW"
    echo "window ${W}x$H density $d text $f insets $i"
    mkdir -p "$OUT/expected"
    # shellcheck disable=SC2086
    target/release/examples/render "$OUT/font.ttf" "$OUT/expected" $W $H $d $f $i
}
prepare() { settle "$@" && draw_expected; } # like `settle`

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

# Restart adb on the phone as root and wait until it answers as root. This
# cuts every connection through adb, also the app's one to the test Mac.
become_root() {
    local said user="" begin=$SECONDS asked=$SECONDS
    said=$(timeout 60 adb root 2>&1 | tr -d '\r') || true
    echo "adb root: $said" | tee "$OUT/adb-root.txt"
    if [[ "$said" == *"cannot run as root"* ]]; then
        fail "this emulator allows no root: $said"
        return 1
    fi
    while ((SECONDS - begin < 120)); do
        # At first the old adb may still answer, so ask who it is.
        sleep 2
        timeout 20 adb wait-for-device 2>>"$OUT/adb-root.txt" || true
        user=$(timeout 15 adb shell id -u 2>>"$OUT/adb-root.txt" | tr -d '\r') || true
        if [[ "$user" == 0 ]]; then
            record "adb came back as root after $((SECONDS - begin))s"
            return 0
        fi
        if [[ -n "$user" ]] && ((SECONDS - asked >= 30)); then
            asked=$SECONDS
            timeout 60 adb root >>"$OUT/adb-root.txt" 2>&1 || true
        fi
    done
    timeout 15 adb devices -l >>"$OUT/adb-root.txt" 2>&1 || true
    fail "adb did not come back as root within 120s (user: ${user:-no answer}; 'adb root' said: ${said:-nothing})"
    return 1
}

# End the app and start it as a new process with an empty log.
restart_app() {
    local old new="" cleared=0
    old=$(adb shell pidof com.sidescreen.client | tr -d '\r') || true
    adb shell am force-stop com.sidescreen.client || true
    for _ in 1 2 3 4 5; do adb logcat -c && { cleared=1; break; }; sleep 1; done
    ((cleared)) || { fail "the old log cannot be cleared"; return 1; }
    adb shell am start -W -n com.sidescreen.client/android.app.NativeActivity || true
    for _ in $(seq 30); do
        new=$(adb shell pidof com.sidescreen.client | tr -d '\r') || true
        if [[ -n "$new" && "$new" != "$old" ]] && adb logcat -d -s SideScreen | grep "SideScreen [0-9.]* starting" >/dev/null; then
            echo "the app runs as process $new (before: ${old:-none})"
            return 0
        fi
        sleep 1
    done
    fail "the app did not start again (process before: ${old:-none}, now: ${new:-none})"
    return 1
}

# Errors of the connection in a log. Only the test itself may cause any.
connection_errors() { grep -E "[WE] SideScreen: (Session|send|breach of the protocol|unexpected)" "$1" || true; }
no_connection_errors() { # log, when
    local found; found=$(connection_errors "$1")
    if [[ -n "$found" ]]; then fail "a connection error that this test did not cause, $2: $(head -3 <<<"$found" | xargs -0)"; else pass "no connection error $2"; fi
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
