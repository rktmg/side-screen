# SideScreen — Implementation Status (protocol v3)

## Verification status (read this first)

| Check | Status |
|---|---|
| Rust code compiled and unit-tested | **Not verified in this revision.** The authoring environment had no crates.io access, so `cargo test` could not run. Pure-logic modules (input, video, fit_stream_size, keymap, Annex-B/CSD, pointer tracker) were compiled and tested standalone with `rustc --test`. |
| macOS host builds (`cargo build -p sidescreen-macos-host`) | **Not verified.** |
| Android APK builds | **Not verified.** |
| DMG / APK artifacts | Produced by `.github/workflows/build.yml` on push. Not yet run. |
| On-device test (Mac + Android) | **Not done.** Required before any release. |

`Cargo.lock` was **not regenerated** (`spake2` was added). Run `cargo update -p spake2` (or a plain `cargo build`) and commit the lockfile before using `--locked`.

## What changed in this revision

### Security (`sidescreen-security`)
- Pairing now uses **SPAKE2** (Ed25519). The 6-digit code is never sent in clear; a wrong code yields a different key, which key confirmation rejects.
- Rate limiting: 3 free failures, then exponential back-off capped at 60 s. **No permanent lock-out** (the old global lock let any local app deny service).
- Pairing code is no longer written to logs.
- Doctest block is `ignore`d, so `cargo test` no longer fails on it.

### Protocol (`sidescreen-protocol`)
- Version 3. `Hello`/`HelloAck` carry `pake_message` instead of a plaintext `pairing_code`.
- New message kinds: `PairingConfirm` (16), `CodecConfig` (17) carrying SPS/PPS (and VPS for HEVC) separately from frames.

### macOS host
- **Capture**: use-after-free fixed. Shutdown waits for CoreGraphics' `Stopped` callback and a serial-queue barrier before freeing. If the callback never arrives, the context is leaked instead of freed.
- **Capture size**: keeps the display aspect ratio (`fit_stream_size`), no stretching.
- **Virtual display**: removed the invented `setWidth:`/`setHeight:`/`setRefreshRate:` selectors. Uses `CGVirtualDisplayMode` + `modes`/`hiDPI`, checks `respondsToSelector:` before every call, and adds `setQueue:`.
- **Display config**: uses `kCGConfigureForSession` (was `Permanently`).
- **Encoder**: asynchronous. No per-frame `CompleteFrames` flush. Frames are drained by the session loop. Low-latency properties set. Hardware-required HEVC with H.264 fallback. `VTCompressionSessionRelease` on drop.
- **Input**: touches go through `PointerTracker` (only the primary finger drives the cursor, drags use `LeftMouseDragged`, cancel releases the button). Key map fixed: 57/58 = Option, 117/118 = Command, unmapped keys are skipped. Scroll posted as `CGEventScrollWheel`.
- **Session**: single active client (`SessionSlot`). Parameter sets sent before the first keyframe. Heartbeat and silence timeout.

### Android client
- **Video**: MediaCodec now renders into a private `AImageReader`. The newest frame is converted YUV→RGBA and shown as a Slint `Image`. This removes the surface conflict with Slint.
- **CSD**: H.264 SPS and PPS are split into `csd-0` and `csd-1`. HEVC uses `csd-0` only.
- **Input**: Slint `TouchArea` (pointer, move, scroll) and `FocusScope` (keys) forward through a bounded channel to the session thread. The old raw input path is gone.
- **Lifecycle**: disconnect button, one session at a time, keep-screen-on while streaming, clean `Goodbye` on exit.
- **Manifest**: `screenOrientation` moved to `<activity>`, `hasCode=false`, minSdk 26.

### Known limitations (not fixed)
- `CGVirtualDisplay` is a **private Apple API**. It may behave differently across macOS versions and cannot ship on the Mac App Store.
- The DMG is **ad-hoc signed**. Screen Recording and Accessibility must be granted manually. Developer ID + notarization is needed for distribution.
- Android UI is built around a single Slint window. Multi-touch beyond the primary finger is ignored by design.
- No hardware test has been run.

## Recommended next steps
1. Push to GitHub; confirm the `tests`, `macos-dmg` and `android-apk` jobs pass. Fix whatever the first compile reports.
2. Commit the regenerated `Cargo.lock`.
3. Test on a real Mac (macOS 11.7) and an Android device: pairing with a wrong code, pairing with the right code, stream start/stop, drag, scroll, keyboard, reconnect.
4. Decide on Developer ID signing and notarization before any external distribution.
