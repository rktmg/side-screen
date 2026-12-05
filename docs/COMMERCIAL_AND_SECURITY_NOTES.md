# Commercial and security notes

- The project code in this archive is licensed under MIT; third-party crates retain their own licenses. Generate and review a complete dependency license inventory before commercial release.
- Slint is used for the shared Rust UI. For a proprietary desktop/mobile application, Slint offers a Royalty-free License at no cost subject to its attribution requirement; this UI includes a visible “Powered by Slint” attribution. Review the exact license terms and third-party notices before distribution. The MIT license of this repository does not relicense Slint. See the [official Slint license](https://github.com/slint-ui/slint/blob/master/LICENSE.md).
- ADB reverse is a USB transport tunnel, not encryption. USB debugging authorization is a device-level trust decision. The current six-digit pairing code is prototype-grade and must be replaced by a reviewed cryptographic handshake and secure session design before commercial use.
- The Android `INTERNET` permission is needed for TCP sockets even when connecting only to localhost through ADB reverse. The app does not implement Wi-Fi discovery or bind a LAN server.
- Secrets must not be stored in the JSON settings file. Use macOS Keychain and Android Keystore when persistent device credentials are implemented.
- The supplied legacy project references `CGVirtualDisplay` APIs. This rewrite intentionally does not port undocumented APIs. Genuine extended virtual display support remains a release blocker until a supported macOS architecture is proven.
