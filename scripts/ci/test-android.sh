#!/usr/bin/env bash
# Run the APK in an emulator against a test host that streams a video file.
# Note: with pipefail, `... | grep -q` can fail although grep matched, because
# the writer is cut off. Pipes therefore use `grep >/dev/null`.
set -Eeuo pipefail
cd "$(dirname "$0")/../.."
APK="$1"; API="$2"
OUT="$PWD/test-output"; mkdir -p "$OUT"
RESULTS="$OUT/results.txt"; : >"$RESULTS"
source scripts/ci/emulator.sh

# However this ends, say how far it came, and keep what explains it.
SECTION="setting up"; WHERE=""; COMPLETE=0
section() { SECTION="$*"; echo "=== $*"; }
finish() {
    trap - EXIT ERR; set +e
    ((COMPLETE)) || fail "the test stopped early, during '$SECTION'${WHERE:+ ($WHERE)}; nothing after that was tested"
    if timeout 20 adb shell true 2>/dev/null; then
        timeout 60 adb logcat -d >"$OUT/final-logcat.txt"
        timeout 60 adb shell dumpsys window >"$OUT/final-windows.txt"
        shot final
    fi
    if ((FAILED)); then
        echo "=== the app's last messages"
        grep -hE " SideScreen: |Fatal signal|FATAL|DEBUG   :|ANR in" "$OUT/final-logcat.txt" | tail -60
    fi
    echo "=== the test Mac"; cat "$OUT/host.log" 2>/dev/null
    [[ ! -e "$OUT/host.txt" ]] || sort "$OUT/host.txt" | cut -c1-60 | uniq -c | sort -rn | head -20
    echo "=== results"; cat "$RESULTS"
    exit "$FAILED"
}
trap finish EXIT
trap 'WHERE="line $LINENO: $BASH_COMMAND"' ERR
SDK="$ANDROID_HOME"
IMAGE="system-images;android-$API;google_apis;x86_64"
export PATH="$SDK/platform-tools:$SDK/emulator:$(ls -d "$SDK"/cmdline-tools/*/bin | tail -1):$PATH"

# avdmanager and emulator otherwise disagree about where devices live.
export ANDROID_USER_HOME="$HOME/.android" ANDROID_AVD_HOME="$HOME/.android/avd"
mkdir -p "$ANDROID_AVD_HOME"

echo 'KERNEL=="kvm", GROUP="kvm", MODE="0666", OPTIONS+="static_node=kvm"' | sudo tee /etc/udev/rules.d/99-kvm.rules >/dev/null
sudo udevadm control --reload-rules; sudo udevadm trigger --name-match=kvm
(yes || true) | sdkmanager --install "$IMAGE" emulator platform-tools >/dev/null
echo no | avdmanager create avd -n test -k "$IMAGE" -d pixel_6 --force >/dev/null
sudo apt-get update -qq; sudo apt-get install -y -qq ffmpeg python3-pil >/dev/null 2>&1 || true
ffmpeg -v error -y -f lavfi -i testsrc2=size=1920x1080:rate=30 -t 4 -pix_fmt yuv420p -c:v libx264 \
    -profile:v main -bf 0 -g 60 -bsf:v h264_mp4toannexb "$OUT/video.h264"
cargo build -q --release --locked --example replay -p sidescreen-session

ls -l /dev/kvm || echo "no KVM: the emulator will be very slow"
booted() { [[ "$(timeout 5 adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" == 1 ]]; }
# Booting normally takes two to three minutes. Now and then an emulator hangs;
# start over then instead of waiting forever.
READY=0
for attempt in 1 2 3; do
    BEGIN=$SECONDS
    emulator -avd test -no-window -no-audio -no-boot-anim -no-snapshot -wipe-data -gpu swiftshader_indirect -memory 4096 >"$OUT/emulator-$attempt.log" 2>&1 &
    EMULATOR=$!
    while ((SECONDS - BEGIN < 330)); do
        booted && { READY=1; break; }
        kill -0 $EMULATOR 2>/dev/null || break
        sleep 2
    done
    ((READY)) && break
    echo "emulator attempt $attempt did not boot"; tail -5 "$OUT/emulator-$attempt.log"
    kill -9 $EMULATOR 2>/dev/null || true; pkill -9 -f qemu-system || true
    timeout 20 adb kill-server || true
    sleep 5
done
((READY)) || { fail "no emulator booted, nothing was tested"; exit 1; }
echo "booted after $((SECONDS - BEGIN))s, attempt $attempt"
adb shell settings put global window_animation_scale 0
adb shell settings put secure immersive_mode_confirmations confirmed # no one-time system hint
adb shell input keyevent 82 || true
sleep 8

adb pull -q /system/fonts/Roboto-Regular.ttf "$OUT/font.ttf"
cargo build -q --release --locked --example render -p sidescreen-ui

# Where to tap: `at menu disconnect`
at() { awk -v s="$1" -v b="$2" '$1 == s && $2 == b { print $3, $4 }' "$OUT/expected/positions.txt"; }
turn() { # portrait or landscape
    for _ in 1 2 3 4; do
        settle || return 1
        if [[ $1 == "$( ((H > W)) && echo portrait || echo landscape)" ]]; then draw_expected; return; fi
        adb emu rotate >/dev/null; sleep 4
    done
    fail "the app does not turn to $1: it is ${W}x$H"
    return 1
}

record "Android $(adb shell getprop ro.build.version.release | tr -d '\r') (API $(adb shell getprop ro.build.version.sdk | tr -d '\r')), emulator"
# The video area must match one of the frames that were sent.
best_match() { # screenshot
    local vh=$H vw=$((H * 16 / 9)); ((vw <= W)) || { vw=$W; vh=$((W * 9 / 16)); }
    local s; s=$(ffmpeg -hide_banner -i "$OUT/video.h264" -loop 1 -i "$OUT/$1.png" -lavfi \
        "[1]crop=$vw:$vh,scale=640:360,format=yuv420p[b];[0]scale=640:360,format=yuv420p[a];[a][b]ssim=stats_file=-:shortest=1" \
        -f null - 2>/dev/null | grep -oE 'All:[0-9.]+' | cut -d: -f2 | sort -n | tail -1) || true
    echo "${s:-none}"
}
wait_video() { # name
    local s
    for _ in $(seq 10); do
        shot "$1"; s=$(best_match "$1")
        above "$s" 0.95 && { record "best match of $1 with a sent frame: $s"; return; }
        sleep 1
    done
    fail "$1 does not show the video ($s)"
}
adb install -r "$APK"
# Google's own services often stop responding on slow emulators. Android then
# covers the screen with a dialog about them. Record it, then switch those
# dialogs off. A hang of SideScreen itself is still found, through the log.
in_front
adb logcat -d | grep "ANR in" | tee -a "$RESULTS" || true
adb shell settings put global hide_error_dialogs 1
adb shell am broadcast -a android.intent.action.CLOSE_SYSTEM_DIALOGS >/dev/null || true
adb logcat -c
rm -rf /tmp/test-mac
stdbuf -oL target/release/examples/replay /tmp/test-mac "$OUT/video.h264" 1920 1080 30 >"$OUT/host.txt" 2>"$OUT/host.log" &
HOST=$!
adb reverse tcp:54321 tcp:54321

adb shell am start -W -n com.sidescreen.client/android.app.NativeActivity
tap() { # screen, button
    local where; where=$(at "$1" "$2")
    [[ -n "$where" ]] || { fail "nothing to tap: '$2' on '$1'"; return; }
    # shellcheck disable=SC2086
    adb shell input tap $where
}

section "portrait and landscape"
turn landscape; wait_screen 1-new-mac-landscape new
turn portrait; wait_screen 1-new-mac new
tap new mac
for _ in $(seq 20); do grep -q "^NUMBER" "$OUT/host.txt" && break; sleep 0.5; done
RENDER_NUMBER="$(sed -n 's/^NUMBER \([0-9]*\).*/\1/p' "$OUT/host.txt" | tail -1)"; export RENDER_NUMBER
[[ -n "$RENDER_NUMBER" ]] || fail "the Mac shows no number"
prepare; wait_screen 2-number number
grep -q STREAMING "$OUT/host.txt" && fail "a picture before the phone confirmed the number"
tap number matches
wait_video 4-streaming
sleep 5; shot 5-streaming-later
grep -q STREAMING "$OUT/host.txt" || fail "no picture was asked for"
cmp -s "$OUT/4-streaming.png" "$OUT/5-streaming-later.png" && fail "the video does not move"
turn landscape; wait_video 5-streaming-landscape
grep -q "SOUND started" "$OUT/host.txt" && pass "the Mac's sound was asked for" || fail "no sound was asked for"
adb logcat -d -s SideScreen | grep "Sound output open" >/dev/null && pass "the phone opened its sound output" || fail "the phone did not open a sound output"

adb shell input tap $((W / 2)) $((H / 2))
adb shell input swipe $((W / 3)) $((H / 3)) $((W * 2 / 3)) $((H * 2 / 3)) 300
adb shell input keyevent 29
sleep 1
grep -q "action: Down" "$OUT/host.txt" && pass "touch arrived" || fail "no touch arrived"
grep -q "Key { key_code: 29, pressed: true }" "$OUT/host.txt" && pass "key arrived" || fail "no key arrived"

# Leave the app and come back while streaming.
adb shell input keyevent 3; sleep 3
adb shell am start -n com.sidescreen.client/android.app.NativeActivity; sleep 2; wait_video 6-resumed
if [[ -n "$(at streaming menu)" ]]; then tap streaming menu; else adb shell input keyevent 4; fi
sleep 2; shot 7-menu
tap menu disconnect
for _ in $(seq 20); do adb logcat -d | grep 'Session ended' >/dev/null && break; sleep 1; done
wait_screen 8-disconnected ended
same_screen 8-disconnected ended 0.99

section "reconnect"
tap ended mac
wait_video 9-reconnected
[[ $(grep -c STREAMING "$OUT/host.txt") == 2 && $(grep -c "^NUMBER" "$OUT/host.txt") == 1 ]] && pass "reconnected after disconnecting" || fail "did not reconnect"

section "the connection breaks"
host() { stdbuf -oL target/release/examples/replay "$1" "$OUT/video.h264" 1920 1080 30 >>"$OUT/host.txt" 2>>"$OUT/host.log" & HOST=$!; }
kill -9 $HOST; sleep 1.5; shot 9-reconnecting
adb logcat -d | grep "Trying to reconnect" >/dev/null && pass "a lost connection is noticed" || fail "a lost connection is not noticed"
host /tmp/test-mac; wait_video 9-back-again
[[ $(grep -c STREAMING "$OUT/host.txt") == 3 ]] && pass "reconnected by itself" || fail "did not reconnect by itself"

section "the menu and the settings"
# What the app says about itself and the phone.
prop() { adb shell getprop "$1" | tr -d '\r'; }
export RENDER_ANDROID RENDER_PHONE RENDER_BUILD="${GITHUB_SHA:-}"
RENDER_ANDROID="$(prop ro.build.version.release) (API $(prop ro.build.version.sdk))"
RENDER_PHONE="$(prop ro.product.model)"
RENDER_BUILD="${RENDER_BUILD:0:7}"; : "${RENDER_BUILD:=Local build}"
# What the test Mac shows, which the settings of a connected phone say.
export RENDER_SHOWN="1920x1080@30" RENDER_SOUND=playing
back() { for _ in $(seq "$1"); do adb shell input keyevent 4; sleep 1; done; }
# The settings from their first leaf. A choice may turn the screen, so it is not
# the choice that turns back: the next one opens the page anew.
first_leaf() { back 1; tap page-menu-connected settings; sleep 1; }
choose() { # a button of the settings, on whichever leaf it is
    local leaf i
    for leaf in $(seq 12); do
        [[ -n "$(at "page-settings-$leaf" "$1")" ]] || continue
        first_leaf
        for ((i = 1; i < leaf; i++)); do tap page-settings-1 next; sleep 0.5; done
        tap "page-settings-$leaf" "$1"; sleep 1
        return
    done
    fail "the settings have no button '$1'"
}
becomes() { # portrait or landscape, by a setting and not by turning the phone
    local _try
    for _try in 1 2 3 4 5; do
        settle || return 0 # which has reported why
        if [[ $1 == "$( ((H > W)) && echo portrait || echo landscape)" ]]; then pass "the setting turns the app to $1"; draw_expected; return 0; fi
        sleep 2
    done
    fail "the setting does not turn the app to $1: it is ${W}x$H"
}
open_settings() { back 1; tap menu open-menu; sleep 1; tap page-menu-connected settings; sleep 1; }
touch_it() { adb shell input tap $((W / 2)) $((H / 2)); adb shell input swipe $((W / 3)) $((H / 3)) $((W / 2)) $((H / 2)) 200; adb shell input keyevent 30; sleep 2; }
since() { tail -n "+$((BEFORE + 1))" "$OUT/host.txt"; }

if prepare; then
    back 1; tap menu open-menu; wait_screen 20-menu page-menu-connected
    tap page-menu-connected settings; wait_screen 21-settings page-settings-1
    choose portrait; becomes portrait
    choose touch-off
    choose landscape; becomes landscape
    back 2; BEFORE=$(wc -l <"$OUT/host.txt"); touch_it
    if since | grep -E "Pointer|Scroll" >/dev/null; then fail "touch reaches the Mac although it is off"
    elif since | grep "Key { key_code: 30" >/dev/null; then pass "touch is off, and keys still work"
    else fail "with touch off, keys do not work either"; fi
    open_settings; choose touch-on; choose auto
    BEFORE=$(wc -l <"$OUT/host.txt")
    choose 720p; sleep 2; choose 1080p; sleep 2
    [[ "$(since | grep LIMIT | xargs)" == "LIMIT 1280x720 LIMIT 1920x1080" ]] && pass "the resolution can be chosen" || fail "the Mac was not asked for 720p and then 1080p"
    settle && draw_expected && first_leaf && wait_screen 22-settings-again page-settings-1
    back 1; tap page-menu-connected about; wait_screen 23-about page-about
    back 1; tap page-menu-connected diagnostics; sleep 3; shot 24-diagnostics
    back 2; BEFORE=$(wc -l <"$OUT/host.txt"); touch_it
    since | grep "action: Down" >/dev/null && pass "touch is on again" || fail "touch does not work after it was off"
    wait_video 25-after-the-settings
    [[ $(grep -c STREAMING "$OUT/host.txt") == 5 ]] && pass "no page or setting interrupts the connection" || fail "the connection was interrupted by a page or setting"
fi

adb logcat -d >"$OUT/logcat.txt"
section "15 cold starts on a busy phone"
# The app used to hang on a dark screen if its window arrived while its render
# thread was still starting. Busy loops make that more likely.
adb shell 'for i in 1 2 3 4 5 6; do (end=$(($(date +%s) + 240)); while [ $(date +%s) -lt $end ]; do :; done) & done' >/dev/null 2>&1 &
STARTED=0; : >"$OUT/logcat-cold-starts.txt"; adb logcat -c || true
keep_log() { timeout 60 adb logcat -d >>"$OUT/logcat-cold-starts.txt" || echo "a part of the log is missing"; }
answers() { for _ in 1 2 3 4 5; do timeout 15 adb shell true 2>/dev/null && return; sleep 2; done; return 1; }
for _ in $(seq 15); do
    answers || { fail "the emulator no longer answers"; exit 1; }
    # adb itself sometimes fails while the emulator is this busy.
    adb shell am force-stop com.sidescreen.client || true
    keep_log; adb logcat -c || true
    for _ in 1 2 3; do
        adb shell am start -n com.sidescreen.client/android.app.NativeActivity >/dev/null && break
        sleep 1
    done
    for _ in $(seq 30); do
        adb logcat -d -s SideScreen | grep "Window [0-9]" >/dev/null && { STARTED=$((STARTED + 1)); break; }
        sleep 1
    done
done
[[ $STARTED == 15 ]] && pass "15 of 15 cold starts" || fail "only $STARTED of 15 cold starts"
# Without a valid window `prepare` has already failed; the rest is still checked.
if prepare 90; then wait_screen 10-after-cold-starts available; else shot 10-after-cold-starts; in_front; fi
keep_log
grep " SideScreen: " "$OUT/logcat-cold-starts.txt" | tail -5 || true
adb shell pidof com.sidescreen.client || fail "the app is not running"
grep -hE " SideScreen: |Fatal signal|FATAL|DEBUG   :|ANR in" "$OUT/logcat.txt" | tail -60 || true
SWAPS=$(grep -c "eglSwapBuffers" "$OUT/logcat.txt" || true)
((SWAPS <= 40)) && pass "no drawing to a missing window ($SWAPS refused pictures)" || fail "$SWAPS pictures drawn to a missing window"
# Other apps on the emulator crash and hang too; only SideScreen counts here.
OUR_CRASH='>>> com\.sidescreen\.client <<<|ANR in com\.sidescreen|Fatal signal.*screen'
if grep -hE "$OUR_CRASH" "$OUT/logcat.txt" "$OUT/logcat-cold-starts.txt"; then
    fail "SideScreen crashed or hung"
else
    pass "no crash or hang of SideScreen"
fi

section "the navigation bar"
# Another window gets the focus and gives it back.
adb shell cmd statusbar expand-notifications || true
sleep 3; in_front; adb shell cmd statusbar collapse || true
bars_stay_away 11-after-notifications "after the notifications"
adb shell input keyevent 3; sleep 3
adb shell am start -n com.sidescreen.client/android.app.NativeActivity >/dev/null || true
bars_stay_away 12-after-home "after leaving the app and coming back"

# What follows needs root. Getting it cuts the connection, and the app then
# rightly shows a message about that. So keep what there is, and go on with a
# new process and a clean screen.
section "adb as root"
timeout 60 adb logcat -d >"$OUT/logcat-before-root.txt" || fail "the log before 'adb root' is missing"
timeout 60 adb shell dumpsys window >"$OUT/windows-before-root.txt" || true
no_connection_errors "$OUT/logcat-before-root.txt" "before adb restarted"
become_root || exit 1
TUNNEL=0
for _ in 1 2 3 4 5; do adb reverse tcp:54321 tcp:54321 && { TUNNEL=1; break; }; sleep 2; done
((TUNNEL)) || { fail "no tunnel to the test Mac after 'adb root'"; exit 1; }
# The lost connection belongs to it; anything else does not.
timeout 60 adb logcat -d >"$OUT/logcat-root.txt" || fail "the log after 'adb root' is missing"
connection_errors "$OUT/logcat-root.txt" | sed 's/^/expected: /' | grep "Connection lost: " || true
grep -v "Session: Connection lost: " "$OUT/logcat-root.txt" >"$OUT/logcat-root-rest.txt" || true
no_connection_errors "$OUT/logcat-root-rest.txt" "other than the cut one while adb restarted"
restart_app || exit 1
BEFORE=$FAILED; FAILED=0; CLEAN=0
if prepare 90; then wait_screen 13-after-root available; fi
if ((!FAILED)); then CLEAN=1; FAILED=$BEFORE; pass "the app started again with a clean screen"; fi
if ((!CLEAN)); then
    fail "no clean screen after 'adb root', so the return of the navigation bar was not tested"
elif ((API != 28 && API != 29)); then
    skip "Android showing the bars by itself: only Android 9 and 10 take the flags away"
else
    section "Android shows the navigation bar"
    came_back() { adb logcat -d -s SideScreen | grep -c "showed the system bars again" || true; }
    BEFORE=$(came_back)
    show_the_bars "$API" || true
    for _ in $(seq 20); do (($(came_back) > BEFORE)) && break; sleep 0.5; done
    if (($(came_back) > BEFORE)); then
        pass "the app notices when Android shows the bars"
    else
        fail "the app did not notice that Android shows the bars, or this test could not make Android show them"
    fi
    bars_stay_away 14-after-the-bars "after Android has shown the bars"
fi
timeout 60 adb logcat -d >"$OUT/logcat-after-root.txt" || fail "the log of the navigation bar is missing"
no_connection_errors "$OUT/logcat-after-root.txt" "after the app started again"

# Prove that the check for crashes would notice one: crash the app, last.
adb shell 'kill -SEGV $(pidof com.sidescreen.client)' || true
sleep 8
adb logcat -d >"$OUT/logcat-deliberate-crash.txt" || true
if grep -hE "$OUR_CRASH" "$OUT/logcat-deliberate-crash.txt" | head -2; then
    pass "a deliberate crash is detected"
else
    fail "a deliberate crash was not detected"
fi
COMPLETE=1 # `finish` prints the results and decides
