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
| Phone | Android 8.0 or newer, 64-bit |
| On the Mac | `adb`, for example `brew install android-platform-tools` |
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

1. Open SideScreen on the Mac and on the phone.
2. Type the six-digit code from the Mac on the phone and tap *Connect*.
3. Choose under *Phone shows* what to stream: this Mac's main display, any other
   monitor connected to it, or an extra display.
4. To disconnect, tap the button beside the picture or go back on the phone.

The phone app works upright and sideways; sideways gives the larger picture. If
the connection breaks, it tries to reconnect for a minute. A wrong code, or a
new one after restarting the Mac app, must be typed in.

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
| `crates/sidescreen-security` | Pairing code, key exchange, encrypted framing |
| `crates/sidescreen-crypto` | The cryptographic primitives |
| `crates/sidescreen-ui` | The phone's user interface and font renderer |
| `crates/sidescreen-display` | Display list and the extra display |
| `crates/sidescreen-usb` | Finding `adb`, phones and the tunnel |

See [docs/SECURITY.md](docs/SECURITY.md) and
[docs/LIMITATIONS.md](docs/LIMITATIONS.md).
