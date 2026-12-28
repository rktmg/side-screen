# SideScreen

Use an Android phone as a second screen for a Mac, over a USB cable.

- The phone mirrors the Mac's screen, or is a second screen of its own.
- Touch, a mouse and a keyboard connected to the phone control the Mac.
- USB only: the Mac listens on `127.0.0.1`, reached through `adb reverse`. Phones
  that adb reaches over Wi-Fi are refused.
- With macOS 13 or newer the phone also plays the Mac's sound.
- The picture, the sound and all input are encrypted.
- Written in Rust with **no third-party crates**. Only the operating systems'
  own frameworks are used, through hand-written declarations.

## Requirements

| | |
|---|---|
| Mac | macOS 11 or newer, Intel or Apple silicon |
| Phone | Android 9 (API 28) or newer, 64-bit |
| On the Mac | Google's `adb`. SideScreen can download it; Android Studio or Homebrew also do |
| Cable | A USB cable that carries data |

## Install

**Mac:** open the DMG and drag SideScreen to Applications. The app is not
notarized by Apple, so the first time right-click it and choose *Open*. If macOS
still refuses, run:

    xattr -dr com.apple.quarantine /Applications/SideScreen.app

Allow *Screen Recording* (required) and *Accessibility* (for touch) when asked,
then quit and reopen SideScreen. macOS ties these permissions to the exact
build, so they must be granted again after every update.

**Then, once:**

1. In SideScreen's window, if it says that adb is missing, press *Install ADB…*.
   It asks you to agree to Google's licence, downloads Platform-Tools from
   dl.google.com and keeps them only if Google signed them.
2. On the phone, turn on *Developer options → USB debugging*, connect the cable
   and tap *Allow*.
3. Press *Install on Phone…*. An existing SideScreen is updated, never removed.
   This button is there if the DMG was built with the phone app inside; otherwise
   run `adb install -r SideScreen.apk`.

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

Under *Phone shows* in the Mac's window, choose *Mirror this Mac*, another
monitor, or *Extended display (second screen)*. The extended display is a monitor
of its own: arrange it in *System Preferences → Displays* and drag windows onto
it. Its size (720p, 1080p, 1440p) and refresh rate (30 or 60 Hz) are in the same
card. It comes when a phone connects, stays for two minutes after the phone has
gone, and returns to where you put it. To disconnect, tap the button beside the
picture or go back on the phone.

On the phone's picture, tap to click, move one finger to drag, move two fingers
to scroll, and tap with a second finger to right click.

If the cable comes loose, the phone reconnects by itself for a minute. To stop
trusting a phone, choose it under *Trusted phones* and click *Remove*. To forget a
Mac, tap the three dots beside it, or open *Menu → Trusted Macs* on the phone.
The menu also has help for every step, and is there while the phone shows the
Mac's screen, too.

*Menu → Settings* on the phone:

- **Display mode:** as chosen on the Mac, Extend or Mirror.
- **Resolution and frame rate:** Native, 720p, 1080p, 1440p, 4K where there are
  that many pixels, or your own size; 30 or 60 pictures per second.
- **Picture size:** Fit, Fill, 1:1 or your own zoom and position.
- **Screen rotation:** Auto, Portrait or Landscape.
- **Touch controls the Mac:** when off, no touch, pointer or wheel is sent. The
  picture and a keyboard still work.
- **Audio:** the Mac's sound on the phone, with volume and mute. Needs macOS 13
  or newer.

More in [docs/SOUND-AND-DISPLAY.md](docs/SOUND-AND-DISPLAY.md).

*Menu → Diagnostics* shows what works: USB debugging, the connection, the size of
the Mac's screen, pictures per second and the last error.

## Build

    bash scripts/check.sh           # lints and tests
    bash scripts/build-macos.sh     # dist/macos/SideScreen-<version>.dmg
    bash scripts/build-android.sh   # dist/android/SideScreen.apk (needs SDK + NDK)
    SIDESCREEN_APK=dist/android/SideScreen.apk bash scripts/build-macos.sh   # DMG with the phone app
    bash scripts/release.sh <dmg> <apk>   # both, with SHA-256 sums and a manifest

GitHub Actions does the same on every push, then installs the results on real
macOS runners and Android emulators and checks that the picture arrives.

## Code

| Path | Contents |
|---|---|
| `apps/macos-host` | Mac app: AppKit window, capture, encoding, input |
| `apps/android-client` | Android app: NativeActivity, OpenGL, MediaCodec |
| `crates/sidescreen-session` | Pairing and streaming logic for both ends |
| `crates/sidescreen-protocol` | Message formats |
| `crates/sidescreen-audio` | Sound format, buffer and the clock shared with the picture |
| `crates/sidescreen-security` | Device keys, trust, encrypted framing |
| `crates/sidescreen-crypto` | The cryptographic primitives |
| `crates/sidescreen-ui` | The phone's user interface and font renderer |
| `crates/sidescreen-display` | Display list and the extra display |
| `crates/sidescreen-usb` | Finding `adb`, phones and the tunnel |

See [docs/SECURITY.md](docs/SECURITY.md) and
[docs/LIMITATIONS.md](docs/LIMITATIONS.md).
