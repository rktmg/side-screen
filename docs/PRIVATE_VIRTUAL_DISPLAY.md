# Private Virtual Display — CGVirtualDisplay

## What it is
CGVirtualDisplay / CGVirtualDisplayDescriptor / CGVirtualDisplaySettings are
private Objective-C classes in CoreGraphics.framework. They allow an app to
create a genuine virtual display that appears in CGGetActiveDisplayList() and
in System Settings → Displays.

## Availability
Confirmed available on macOS 10.15 Catalina through 14 Sonoma.
Expected to work on macOS 11.7.11 Big Sur (this project's target).
No App Store use is possible.

## How the implementation works (crates/sidescreen-display/src/lib.rs)
1. `dlopen("libobjc.A.dylib")` to load the ObjC runtime.
2. `objc_getClass("CGVirtualDisplay")` — if null → `VirtualDisplayApiMissing`.
3. Allocate `CGVirtualDisplayDescriptor` via `[alloc]`, set:
   - `name`: "SideScreen Virtual Display"
   - `sizeInMillimeters`: derived from pixel dimensions
   - `maxPixelsWide` / `maxPixelsHigh`: for HiDPI factor
   - `productID`, `vendorID`, `serialNum`
4. Allocate `CGVirtualDisplaySettings`, set `width`, `height`, `refreshRate`.
5. `[[CGVirtualDisplay alloc] initWithDescriptor:]` → keep the ObjC object alive
   in a Mutex-protected registry (dropping it removes the display).
6. Read `vd.displayID` → CGDirectDisplayID.
7. If displayID == 0 → signing or entitlement missing.

## Why displayID == 0 on unsigned builds
CGVirtualDisplay requires the binary to be signed with a Developer ID certificate.
An unsigned build (e.g. `cargo run`) will return displayID 0 and log an error.

**To test:**
```bash
codesign --sign "Developer ID Application: Your Name (TEAMID)" \
  --entitlements entitlements.plist \
  dist/macos/SideScreen
```

Required entitlements: none documented publicly, but `com.apple.security.cs.allow-dyld-environment-variables`
may be needed for development. Some developers report the app works with standard
Developer ID signing and no extra entitlements.

## Distribution
- **Outside Mac App Store**: legal, subject to Apple's Developer Program Agreement.
- **Mac App Store**: not allowed (private API).
- **Notarization**: required for distribution to users on macOS 10.15+.

## Runtime failure handling
If `CGVirtualDisplay` is unavailable or displayID == 0, the app shows a clear error
in the UI: "Virtual display creation failed — sign the binary with Developer ID."
It does not pretend a display was created.
