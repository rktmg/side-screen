# Known limitations

- **Private API.** The extra display uses `CGVirtualDisplay`, which Apple does not
  document. It may change with any macOS update and is not allowed in the Mac App
  Store. Every call is checked first, so a change produces a message, not a crash.
- **Extended display.** It is landscape unless the phone's rotation is set to
  Portrait or a tall custom size is chosen. Tall desktops, sizes asked for by the
  phone, and macOS 11 were not tried on a real Mac; CI creates a landscape one on
  newer macOS.
- **Sound needs macOS 13.** Older versions cannot record the system's sound
  without an added audio driver. The capture has been type-checked and has never
  run on a Mac.
- **Sound.** Stereo only, not compressed. It plays on the phone and still on the
  Mac. The phone app does not take part in Android's audio focus, so another app
  may play at the same time. It is quiet while the app is not on screen.
- **Installing adb** takes Google's newest Platform-Tools. SideScreen checks that
  it runs before keeping it, but cannot offer an older one if it does not.
  Version 37.0.3 is built for macOS 11 and newer; a later one may need more.
- **Deprecated API.** Screen capture uses `CGDisplayStream`. It works on macOS 11
  to 15. Apple has announced its replacement (ScreenCaptureKit, macOS 12.3+).
- **Signing.** The DMG is signed ad hoc and not notarized. The APK built in CI is
  signed with a throw-away key, so uninstall the old version before installing a
  build from another run. Set `CODESIGN_IDENTITY` and `ANDROID_KEYSTORE` to use
  your own identities.
- **HEVC** is used only if the Mac encodes it in hardware, otherwise H.264.
- **USB debugging** must be on, and the Mac needs `adb`. A connection without
  both (Android Open Accessory) would need a new USB layer.
- One cable leads to one Mac, so only one Mac can be *Available* at a time. Other
  trusted Macs are listed as *Disconnected*.
- The phone looks for a Mac only while the app is open.
- In the background a connection goes on, without sound. The app has no foreground
  service, so Android may end it there to free memory. The user then opens it and
  chooses the Mac again.
- The phone cannot tell a Mac app that is not open from a missing `adb` or from a
  question about USB debugging that waits or was refused. It then lists every
  step; the Mac's window names the reason.
- *Screen rotation* is a wish: Android ignores it in a divided screen, and
  newer versions may ignore it on tablets.
- *Pictures per second* counts what the phone has shown, not what the Mac sent.
- SideScreen starts only an `adb` signed by Google. With another one, for example
  built by yourself or from MacPorts, run `adb start-server` before. A server that
  runs already is used.
- **Start at login** uses a launch agent, because Apple's newer way needs macOS
  13. The app must be in an Applications folder.
- Both apps must have the same protocol version. Otherwise they say so.
- One phone at a time. There is no on-screen keyboard. A finger that rests
  without moving clicks when it is lifted, so there is no press-and-hold.
- The stream is at most 3840 × 2160 at 60 frames per second, and 1920 × 1080
  unless the user chooses otherwise on the phone. 4K was not tried on any device.
  A phone that cannot play a size goes back to the last one that worked.
- **Screen readers.** The phone app draws its own screen. For TalkBack it places
  invisible, described views over the controls. This was tested only against a
  stand-in for Android, not yet with TalkBack on a phone.
- On a phone that the picture fills completely there is no room for a button
  beside it; go back to open the menu.
