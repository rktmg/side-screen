# Remaining implementation work

1. Add a real Slint UI and lifecycle integration for the Mac Host and Android Client.
2. Implement ScreenCaptureKit frame acquisition and VideoToolbox hardware encoding behind `sidescreen-video` traits.
3. Implement Android MediaCodec decoder and surface rendering behind the same frame contract.
4. Implement Android touch collection and macOS event injection with permission handling.
5. Resolve genuine macOS virtual display feasibility. Do not reuse private CGVirtualDisplay APIs without a distribution review. A DriverKit/system extension may require Apple entitlements and user approval.
6. Replace the development six-digit code with reviewed challenge-response authentication, device identity, replay protection and encrypted session transport if the threat model requires it.
7. Integrate the video/control channels, add bounded backpressure, lifecycle recovery and end-to-end tests.
8. Validate Intel/Apple Silicon and actual Android devices.
