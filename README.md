# SideScreen

Use an Android phone as a second screen for a Mac, over a USB cable.

- The phone shows either the Mac's screen or an extra display next to it.
- Touch and a keyboard connected to the phone control the Mac.
- USB only: the Mac listens on `127.0.0.1`, reached through `adb reverse`. Phones
  that adb reaches over Wi-Fi are refused.
- The picture and all input are encrypted.
- Written in Rust with **no third-party crates**. Only the operating systems'
  own frameworks are used, through hand-written declarations.

## Requirements

| | |
|---|---|
| Mac | macOS 11 or newer, Intel or Apple silicon |
| Phone | Android 9 (API 28) or newer, 64-bit |
| On the Mac | Google's `adb`: `brew install android-platform-tools`, or Android Studio |
| Cable | A USB cable that carries data |

## Install

**Phone:** turn on *Developer options → USB debugging*, connect the cable, tap
*Allow* on the phone, then run `adb install SideScreen.apk`.

**Mac:** open the DMG and drag SideScreen to Applications. The app is not
notarized by Apple, so the first time right-click it and choose *Open*. If macOS
still refuses, run:

    xattr -dr com.apple.quarantine /Applications/SideScreen.app

Allow *Screen Recording* (required) and *Accessibility* (for touch) when asked,
then quit and reopen SideScreen. macOS ties these permissions to the exact
build, so they must be granted again after every update.

## Use

1. Open SideScreen on the Mac once. It then stays in the menu bar, also when its
   window is closed, and starts at login. Both can be changed there.
2. Connect the phone by USB and open SideScreen on it. The Mac appears by its
   name.
3. Tap the name.

While there is no Mac, the phone lists every step that leads to one. It says so
if USB debugging is off, if it notices no cable, or if the cable works but
SideScreen is not open on the Mac. Anything else, such as a missing `adb` or a
refused question about USB debugging, is shown in the Mac's window.

The first time, both screens show a number. If it is the same, tap *Same number*
on the phone and click *Allow* on the Mac. After that a tap is enough.

Choose in the Mac's window under *Phone shows* what to stream: this Mac's main
display, any other monitor connected to it, or an extra display. To disconnect,
tap the button beside the picture or go back on the phone.

If the cable comes loose, the phone reconnects by itself for a minute. To stop
trusting a phone, choose it under *Trusted phones* and click *Remove*. To forget a
Mac, tap the three dots beside it, or open *Menu → Trusted Macs* on the phone.
The menu also has help for every step, and is there while the phone shows the
Mac's screen, too.

*Menu → Settings* on the phone:

- **Resolution:** 720p, 1080p or 1440p, also while the Mac's screen is shown. The
  picture is never larger than the Mac's own screen.
- **Screen rotation:** Auto, Portrait or Landscape.
- **Touch controls the Mac:** when off, no touch, pointer or wheel is sent. The
  picture and a keyboard still work.
- **Picture size:** Fit shows the whole screen, Fill cuts off edges instead of
  leaving black bars.

*Menu → Diagnostics* shows what works: USB debugging, the connection, the size of
the Mac's screen, pictures per second and the last error.

## Build

    bash scripts/check.sh           # lints and tests
    bash scripts/build-macos.sh     # dist/macos/SideScreen-<version>.dmg
    bash scripts/build-android.sh   # dist/android/SideScreen.apk (needs SDK + NDK)

GitHub Actions does the same on every push, then installs the results on real
macOS runners and Android emulators and checks that the picture arrives.

## Code

| Path | Contents |
|---|---|
| `apps/macos-host` | Mac app: AppKit window, capture, encoding, input |
| `apps/android-client` | Android app: NativeActivity, OpenGL, MediaCodec |
| `crates/sidescreen-session` | Pairing and streaming logic for both ends |
| `crates/sidescreen-protocol` | Message formats |
| `crates/sidescreen-security` | Device keys, trust, encrypted framing |
| `crates/sidescreen-crypto` | The cryptographic primitives |
| `crates/sidescreen-ui` | The phone's user interface and font renderer |
| `crates/sidescreen-display` | Display list and the extra display |
| `crates/sidescreen-usb` | Finding `adb`, phones and the tunnel |

See [docs/SECURITY.md](docs/SECURITY.md) and
[docs/LIMITATIONS.md](docs/LIMITATIONS.md).
