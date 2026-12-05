# SideScreen

USB display extension: stream your Mac screen to Android over a physical USB cable.

**No Wi-Fi. No LAN. USB + ADB reverse only. All traffic ChaCha20-Poly1305 encrypted.**

---

## Architecture

```
Mac Host                             Android Client
────────────────────────────────     ────────────────────────────────
CGDisplayStreamCreateWithQueue       ANativeWindow surface
  ↓ BGRA frames                        ↑ rendered frames
VideoToolbox VTCompressionSession    AMediaCodec decoder
  ↓ H.265/H.264 (Annex-B)              ↑ H.265/H.264
                                     
Session layer (ChaCha20-Poly1305)    Session layer (ChaCha20-Poly1305)
  host→client key: video frames        client→host key: input events
  client→host key: InputEvents         host→client key: video frames
                                     
              ADB reverse TCP (127.0.0.1:54321)
                   USB data cable only
```

## Security model

After 6-digit pairing, two directional session keys are derived via
HKDF-SHA256 with separate info strings. All frames are encrypted with
ChaCha20-Poly1305. Replay is rejected via monotonic sequence counters.
See `docs/SECURITY.md` for full details.

## Quick start

```bash
# 1. Check (no hardware needed)
bash scripts/check.sh

# 2. Build Mac Host
bash scripts/build-macos.sh
# Output: dist/macos/SideScreen

# 3. Build Android APK
export ANDROID_NDK_HOME=~/Library/Android/sdk/ndk/25.2.9519653
bash scripts/build-android.sh
# Output: dist/android/SideScreen.apk

# 4. Install APK
adb install dist/android/SideScreen.apk

# 5. Connect
# - USB data cable Mac ↔ Android
# - Approve USB debugging on Android
# - Run SideScreen on Mac (shows 6-digit code)
# - Open SideScreen on Android, enter code, tap Connect
```

## Mac permissions required

| Permission | Purpose |
|-----------|---------|
| Screen Recording | CGDisplayStream capture |
| Accessibility | CGEvent input injection |
| Developer ID signing | CGVirtualDisplay creation |

## Project layout

```
SideScreen-Rust/
├── Cargo.toml                    workspace
├── Cargo.lock                    dependency lock
├── rust-toolchain.toml
├── ui/SideScreen.slint           shared Slint UI
├── apps/
│   ├── macos-host/src/
│   │   ├── main.rs               UI + server
│   │   ├── capture.rs            CGDisplayStreamCreateWithDispatchQueue
│   │   ├── encoder.rs            VideoToolbox VTCompressionSession
│   │   ├── input.rs              CGEvent injection
│   │   └── session.rs            encrypted session pipeline
│   └── android-client/src/
│       ├── lib.rs                NativeActivity + encrypted session
│       └── decoder.rs            AMediaCodec H.264/H.265
├── crates/
│   ├── sidescreen-protocol/      framing, messages, stream state machine
│   ├── sidescreen-security/      HKDF + ChaCha20-Poly1305 + pairing
│   ├── sidescreen-usb/           ADB monitor + reverse
│   ├── sidescreen-display/       CGVirtualDisplay (private API)
│   ├── sidescreen-video/         codecs, formats, ABR
│   ├── sidescreen-input/         coordinate mapping + letterbox
│   ├── sidescreen-core/          AppSettings
│   ├── sidescreen-storage/       atomic JSON persistence
│   ├── sidescreen-diagnostics/   atomic counters
│   └── sidescreen-integration-tests/  platform-independent tests
├── platforms/android/AndroidManifest.xml
├── scripts/
│   ├── check.sh                  fmt + check + test + clippy
│   ├── build-macos.sh
│   ├── build-android.sh
│   └── generate-lockfile.sh
└── docs/
    ├── SECURITY.md
    ├── VIRTUAL_DISPLAY.md
    └── BUILD_GUIDE.md
```

## License
MIT


**Protocol update:** This source uses protocol version 2 for video chunk metadata. The matching macOS host and Android client from this archive must be built and installed together; protocol v1 clients are incompatible. See `IMPLEMENTATION_STATUS.md` for the remaining security and hardware verification limitations.
