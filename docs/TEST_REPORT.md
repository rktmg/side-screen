# Test Report

## Environment
No rustc, cargo, adb, or physical hardware available in the build environment.
All results below are **expected** based on code inspection, not execution.

## Commands to run on Mac

```bash
# Non-hardware tests
cargo fmt --all -- --check
cargo check --workspace
cargo test -p sidescreen-protocol \
           -p sidescreen-security \
           -p sidescreen-input \
           -p sidescreen-video \
           -p sidescreen-storage \
           -p sidescreen-diagnostics \
           -p sidescreen-core \
           -p sidescreen-integration-tests
cargo clippy --workspace --all-targets -- -D warnings

# macOS host build
cargo build --release -p sidescreen-macos-host
```

## Expected test coverage

### sidescreen-protocol (unit)
- frame_roundtrip
- rejects_bad_magic
- rejects_oversized_control
- video_header_encode_decode_roundtrip
- build_and_split_roundtrip
- stream_receiver_lifecycle
- hello_serde / hello_ack_serde

### sidescreen-security (unit)
- pairing_roundtrip
- pairing_wrong_code
- pairing_lockout
- pairing_invalid_format
- nonce_all_zero_rejected / nonce_all_same_rejected / nonce_valid
- key_derivation_deterministic / key_derivation_different_codes
- cipher_encrypt_decrypt / cipher_replay_rejected / cipher_tamper_rejected
- cipher_sequence_advances

### sidescreen-integration-tests
- 13 protocol integration tests
- 10 security integration tests
- 9 input integration tests

### Hardware-only tests (not run here)
- CGDisplayStream frame delivery (needs Screen Recording permission)
- VideoToolbox encode H.264/H.265 (needs Mac hardware)
- CGVirtualDisplay creation (needs Developer ID signing)
- CGEventPost input delivery (needs Accessibility permission)
- AMediaCodec decode + ANativeWindow render (needs Android API 26+)
- End-to-end Mac→Android stream (needs both devices + USB cable)

## Compilation notes
- `cargo check --workspace` will fail on non-macOS for macos-host
  (expected: platform-specific FFI). Use `--target x86_64-apple-darwin`
  or run on macOS.
- `cargo check -p sidescreen-android-client` will fail without Android NDK.
  Exclude from non-Android check with `--exclude sidescreen-android-client`.
