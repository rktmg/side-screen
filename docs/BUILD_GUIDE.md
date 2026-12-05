# Build Guide

## Mac Host

### Requirements
- macOS 11.7.11 or later
- Rust stable ≥ 1.75 (`rustup update stable`)
- Xcode Command Line Tools (`xcode-select --install`)
- ADB in PATH (`brew install android-platform-tools`)

### Non-hardware checks (any platform with rustc)
```bash
bash scripts/check.sh
# runs: fmt + check + test (non-hardware crates) + clippy
```

### macOS release build
```bash
bash scripts/build-macos.sh
# output: dist/macos/SideScreen
```

### Runtime permissions required
1. Screen Recording: System Settings → Privacy → Screen Recording → SideScreen
2. Accessibility: System Settings → Privacy → Accessibility → SideScreen
3. Developer ID signing for virtual display (see VIRTUAL_DISPLAY.md)

## Android Client

### Requirements
- Android NDK r25+ (`ANDROID_NDK_HOME` env var)
- `cargo-apk2` (`cargo install cargo-apk2 --locked`)
- Target added: `rustup target add aarch64-linux-android`

### Build
```bash
bash scripts/build-android.sh
# output: dist/android/SideScreen.apk
```

### Install
```bash
adb install dist/android/SideScreen.apk
```

## Cargo.lock
Cargo.lock is generated on first `cargo build`. It is not committed in this
archive because it references specific registry index checksums that may differ
by Rust toolchain version. Generate with `cargo generate-lockfile`.
