#!/usr/bin/env bash
# Run the APK in an emulator against a test host that streams a video file.
# Note: with pipefail, `... | grep -q` can fail although grep matched, because
# the writer is cut off. Pipes therefore use `grep >/dev/null`.
set -euo pipefail
cd "$(dirname "$0")/../.."
APK="$1"; API="$2"
OUT="$PWD/test-output"; mkdir -p "$OUT"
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
((READY)) || { echo "FAIL: no emulator booted, nothing was tested"; exit 1; }
echo "booted after $((SECONDS - BEGIN))s, attempt $attempt"
adb shell settings put global window_animation_scale 0
adb shell settings put secure immersive_mode_confirmations confirmed # no one-time system hint
adb shell input keyevent 82 || true
sleep 8

adb pull -q /system/fonts/Roboto-Regular.ttf "$OUT/font.ttf"
cargo build -q --release --locked --example render -p sidescreen-ui

# The size of the app's window, as it last reported it.
window() { adb logcat -d -s SideScreen | grep -oE "Window (is now )?[0-9]+x[0-9]+" | tail -1 | grep -oE '[0-9]+' | xargs; }
# Draw what the app should show now, for its window and the phone's settings.
prepare() {
    read -r W H <<<"$(window)"
    local d f i
    read -r d f i <<<"$(adb logcat -d -s SideScreen | grep "Display density" | tail -1 | sed -E 's/.*density ([0-9.]+) text ([0-9.]+) insets \[([^]]*)\].*/\1 \2 \3/; s/,//g')"
    echo "window ${W}x$H density $d text $f insets $i"
    mkdir -p "$OUT/expected"
    # shellcheck disable=SC2086
    target/release/examples/render "$OUT/font.ttf" "$OUT/expected" $W $H $d $f $i
}
# Where to tap: `at menu disconnect`
at() { awk -v s="$1" -v b="$2" '$1 == s && $2 == b { print $3, $4 }' "$OUT/expected/positions.txt"; }
turn() { # portrait or landscape
    for _ in 1 2 3 4; do
        read -r W H <<<"$(window)"
        if [[ $1 == portrait ]]; then ((H > W)) && break; else ((W > H)) && break; fi
        adb emu rotate >/dev/null; sleep 4
    done
    prepare
    if [[ $1 == portrait ]]; then ((H > W)); else ((W > H)); fi || fail "the app does not turn to $1"
}

FAILED=0
RESULTS="$OUT/results.txt"
echo "Android $(adb shell getprop ro.build.version.release | tr -d '\r') (API $(adb shell getprop ro.build.version.sdk | tr -d '\r')), emulator" | tee "$RESULTS"
shot() { adb exec-out screencap -p >"$OUT/$1.png"; }
fail() { echo "FAIL: $*" | tee -a "$RESULTS"; FAILED=1; }
# Which window has the focus, e.g. a system dialog in front of the app.
focus() { adb shell dumpsys window | grep -E "mCurrentFocus|mFocusedWindow" | head -2 | tr -d '\r'; }
pass() { echo "PASS: $*" | tee -a "$RESULTS"; }
# The screenshot must match what the UI code draws on this computer.
same_screen() { # screenshot, expected, minimum similarity
    local s; s=$(ffmpeg -hide_banner -i "$OUT/$1.png" -i "$OUT/expected/$2.ppm" -lavfi "[0]format=rgb24[a];[1]format=rgb24[b];[a][b]ssim" -f null - 2>&1 | grep -oE 'All:[0-9.]+' | cut -d: -f2)
    echo "similarity $1 / $2: ${s:-none}" | tee -a "$RESULTS"
    [[ "${s:-0}" > $3 ]] || fail "$1 does not look like $2"
}
# The video area must match one of the frames that were sent.
best_match() { # screenshot
    local vh=$H vw=$((H * 16 / 9)); ((vw <= W)) || { vw=$W; vh=$((W * 9 / 16)); }
    local s; s=$(ffmpeg -hide_banner -i "$OUT/video.h264" -loop 1 -i "$OUT/$1.png" -lavfi \
        "[1]crop=$vw:$vh,scale=640:360,format=yuv420p[b];[0]scale=640:360,format=yuv420p[a];[a][b]ssim=stats_file=-:shortest=1" \
        -f null - 2>/dev/null | grep -oE 'All:[0-9.]+' | cut -d: -f2 | sort -n | tail -1)
    echo "${s:-0}"
}
wait_video() { # name
    local s
    for _ in $(seq 10); do
        shot "$1"; s=$(best_match "$1")
        [[ "$s" > 0.95 ]] && { echo "best match of $1 with a sent frame: $s" | tee -a "$RESULTS"; return; }
        sleep 1
    done
    fail "$1 does not show the video ($s)"
}
# Slow emulators need time: poll until the expected screen is there.
wait_screen() { # name, expected
    for _ in $(seq 20); do
        shot "$1"
        [[ "$(ffmpeg -hide_banner -i "$OUT/$1.png" -i "$OUT/expected/$2.ppm" -lavfi "[0]format=rgb24[a];[1]format=rgb24[b];[a][b]ssim" -f null - 2>&1 | grep -oE 'All:[0-9.]+' | cut -c5-)" > 0.99 ]] && return
        sleep 1
    done
    fail "$1: '$2' never appeared"
    same_screen "$1" "$2" 0.99
    python3 scripts/ci/where-different.py "$OUT/$1.png" "$OUT/expected/$2.ppm" || true
    echo "in front: $(focus)" | tee -a "$RESULTS"
}
adb install -r "$APK"
# Google's own services often stop responding on slow emulators. Android then
# covers the screen with a dialog about them. Record it, then switch those
# dialogs off. A hang of SideScreen itself is still found, through the log.
echo "in front before the test: $(focus)" | tee -a "$RESULTS"
adb logcat -d | grep "ANR in" | tee -a "$RESULTS" || true
adb shell settings put global hide_error_dialogs 1
adb shell am broadcast -a android.intent.action.CLOSE_SYSTEM_DIALOGS >/dev/null || true
adb logcat -c
rm -rf /tmp/test-mac
stdbuf -oL target/release/examples/replay /tmp/test-mac "$OUT/video.h264" 1920 1080 30 >"$OUT/host.txt" 2>"$OUT/host.log" &
HOST=$!
adb reverse tcp:54321 tcp:54321

adb shell am start -W -n com.sidescreen.client/android.app.NativeActivity
for _ in $(seq 30); do [[ -n "$(window)" ]] && break; sleep 1; done
tap() { adb shell input tap $(at "$1" "$2"); }

echo "=== portrait and landscape"
turn landscape; wait_screen 1-new-mac-landscape new
turn portrait; wait_screen 1-new-mac new
tap new mac
for _ in $(seq 20); do grep -q "^NUMBER" "$OUT/host.txt" && break; sleep 0.5; done
export RENDER_NUMBER="$(sed -n 's/^NUMBER \([0-9]*\).*/\1/p' "$OUT/host.txt" | tail -1)"
prepare; wait_screen 2-number number
grep -q STREAMING "$OUT/host.txt" && fail "a picture before the phone confirmed the number"
tap number matches
wait_video 4-streaming
sleep 5; shot 5-streaming-later
grep -q STREAMING "$OUT/host.txt" || fail "no picture was asked for"
cmp -s "$OUT/4-streaming.png" "$OUT/5-streaming-later.png" && fail "the video does not move"
turn landscape; wait_video 5-streaming-landscape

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

echo "=== reconnect"
tap ended mac
wait_video 9-reconnected
[[ $(grep -c STREAMING "$OUT/host.txt") == 2 && $(grep -c "^NUMBER" "$OUT/host.txt") == 1 ]] && pass "reconnected after disconnecting" || fail "did not reconnect"

echo "=== the connection breaks"
host() { stdbuf -oL target/release/examples/replay "$1" "$OUT/video.h264" 1920 1080 30 >>"$OUT/host.txt" 2>>"$OUT/host.log" & HOST=$!; }
kill -9 $HOST; sleep 1.5; shot 9-reconnecting
adb logcat -d | grep "Trying to reconnect" >/dev/null && pass "a lost connection is noticed" || fail "a lost connection is not noticed"
host /tmp/test-mac; wait_video 9-back-again
[[ $(grep -c STREAMING "$OUT/host.txt") == 3 ]] && pass "reconnected by itself" || fail "did not reconnect by itself"

adb logcat -d >"$OUT/logcat.txt"
echo "=== 15 cold starts on a busy phone"
# The app used to hang on a dark screen if its window arrived while its render
# thread was still starting. Busy loops make that more likely.
adb shell 'for i in 1 2 3 4 5 6; do (end=$(($(date +%s) + 240)); while [ $(date +%s) -lt $end ]; do :; done) & done' >/dev/null 2>&1 &
STARTED=0
for i in $(seq 15); do
    # adb itself sometimes fails while the emulator is this busy.
    adb shell am force-stop com.sidescreen.client || true
    adb logcat -c || true
    for _ in 1 2 3; do
        adb shell am start -n com.sidescreen.client/android.app.NativeActivity >/dev/null && break
        sleep 1
    done
    for _ in $(seq 30); do
        adb logcat -d -s SideScreen | grep "Window [0-9]" >/dev/null && { STARTED=$((STARTED + 1)); break; }
        sleep 1
    done
done
prepare; wait_screen 10-after-cold-starts available
[[ $STARTED == 15 ]] && pass "15 of 15 cold starts" || fail "only $STARTED of 15 cold starts"
adb logcat -d >"$OUT/logcat-cold-starts.txt"
grep " SideScreen: " "$OUT/logcat-cold-starts.txt" | tail -5 || true
adb shell pidof com.sidescreen.client || fail "the app is not running"
grep -hE " SideScreen: |Fatal signal|FATAL|DEBUG   :|ANR in" "$OUT/logcat.txt" | tail -60
SWAPS=$(grep -c "eglSwapBuffers" "$OUT/logcat.txt" || true)
((SWAPS <= 40)) && pass "no drawing to a missing window ($SWAPS refused pictures)" || fail "$SWAPS pictures drawn to a missing window"
# Other apps on the emulator crash and hang too; only SideScreen counts here.
OUR_CRASH='>>> com\.sidescreen\.client <<<|ANR in com\.sidescreen|Fatal signal.*screen'
if grep -hE "$OUR_CRASH" "$OUT/logcat.txt" "$OUT/logcat-cold-starts.txt"; then
    fail "SideScreen crashed or hung"
else
    pass "no crash or hang of SideScreen"
fi
# Prove that the check above would notice: crash the app on purpose, last.
adb root >/dev/null 2>&1 || true
sleep 3; timeout 60 adb wait-for-device || true
adb shell 'kill -SEGV $(pidof com.sidescreen.client)' || true
sleep 8
adb logcat -d >"$OUT/logcat-deliberate-crash.txt" || true
if grep -hE "$OUR_CRASH" "$OUT/logcat-deliberate-crash.txt" | head -2; then
    pass "a deliberate crash is detected"
else
    fail "a deliberate crash was not detected"
fi
cat "$OUT/host.log"
sort "$OUT/host.txt" | cut -c1-60 | uniq -c | sort -rn | head -20
echo "=== results"; cat "$RESULTS"
exit $FAILED
