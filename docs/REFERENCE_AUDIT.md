# Reference notes from SideScreen_main.zip

Inspected archive: `SideScreen_main.zip` (ZIP integrity test passed; 255 entries).

## Relevant original source files

### macOS
- `MacHost/Sources/StreamingServer.swift`
- `MacHost/Sources/VirtualDisplayManager.swift`
- `MacHost/Sources/ScreenCapture.swift`
- `MacHost/Sources/VideoEncoder.swift`
- `MacHost/Sources/CGVirtualDisplayBridge.h`

### Android
- `AndroidClient/app/src/main/java/com/sidescreen/app/MainActivity.kt`
- `AndroidClient/app/src/main/java/com/sidescreen/app/StreamClient.kt`
- `AndroidClient/app/src/main/java/com/sidescreen/app/VideoDecoder.kt`
- `AndroidClient/app/src/main/AndroidManifest.xml`

## Observed existing architecture

- macOS streaming uses Apple's Network framework and a TCP server.
- Android client uses a TCP socket and MediaCodec decoding.
- Existing USB flow includes ADB reverse / localhost TCP forwarding.
- Existing Android manifest contains network-related permissions because the old app also supported wireless features. Those should be reviewed and reduced for a USB-only rewrite, while retaining any permission actually required for local socket use on Android.
- The original virtual display manager references `CGVirtualDisplay`, which requires a separate API-availability and commercial-distribution assessment.

## Migration cautions

- Do not port the old private/undocumented display API without a platform/legal review.
- Do not treat ADB reverse as an encrypted/authenticated channel by itself.
- ADB USB debugging requires explicit user authorization on the Android device.
- Align the single port setting across Host and Client. The original source contains differing port values in different configuration locations; the Rust foundation uses 54321 consistently.
