# Build and source validation

This archive contains source code only; no DMG/APK/AAB is included.

## Prerequisites

- Rust stable with edition 2024 support, Cargo, rustfmt and clippy.
- Slint 1.19.1 dependencies are fetched by Cargo.
- macOS + Xcode Command Line Tools for the Mac Host and CoreGraphics display enumeration.
- Android SDK, Android NDK r30+, JDK and Android platform-tools (`adb`) for Android.
- Android Rust target: `aarch64-linux-android`.

## Validate workspace

```sh
cargo fmt --all
cargo check --workspace
cargo test --workspace
```

Or run `./scripts/check-project.sh`.

## Run Mac Host

```sh
cargo run -p sidescreen-macos-host
```

The Host UI shows ADB state and a one-session six-digit pairing code. The Host polls ADB every three seconds, configures reverse forwarding for authorized devices, and listens only on `127.0.0.1`. The handshake currently ends after pairing; it does not start video streaming.

## Build Android native app library / APK

```sh
rustup target add aarch64-linux-android
cargo install cargo-apk2 --locked
cargo apk2 build --target aarch64-linux-android --lib --release -p sidescreen-android-client
```

The Android app uses Slint's NativeActivity backend (minimum API 26). A physical Android install and USB handshake test are still required. If cargo-apk2 metadata needs adjustment for your installed version, inspect its generated manifest and library name.

Android requires the normal `INTERNET` permission to open a local TCP socket; that permission does not add Wi-Fi discovery or a LAN listener. The only intended Host bind is `127.0.0.1`, reached via ADB reverse over USB.

## Native feature status

ScreenCaptureKit, VideoToolbox, Android MediaCodec, macOS input injection and a genuine macOS virtual display are not implemented in this revision. The UI and handshake are not a complete monitor-streaming product.

## Credentials

Never commit Apple signing certificates, notarization credentials, Android keystores, passwords or private keys.
