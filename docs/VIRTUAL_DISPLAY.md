# Virtual Display — CGVirtualDisplay Private API

## What it is
CGVirtualDisplay / CGVirtualDisplayDescriptor / CGVirtualDisplaySettings are
undocumented private Objective-C classes in CoreGraphics.framework.

## Availability
Confirmed available on macOS 10.15 Catalina through 14 Sonoma.
Expected to work on macOS 11.7.11 Big Sur (this project's target).

## Implementation
The classes are accessed via the ObjC runtime (dlopen + typed objc_msgSend
function-pointer casts). No private symbols are linked directly — the binary
compiles and runs without them, returning `VirtualDisplayApiMissing` if absent.

### Critical bugs fixed in this revision
1. **setSizeInMillimeters: ABI**: Takes a CGSize struct `{width: f64, height: f64}`.
   Previous implementations incorrectly sent two separate f64 arguments. Fixed
   with a typed `MsgCGSize` function pointer.

2. **setWidth:/setHeight: target**: These selectors belong on
   `CGVirtualDisplaySettings`, not `CGVirtualDisplayDescriptor`. Previous
   implementations sent them to the descriptor (no-op), so the resolution
   was never set. Fixed.

3. **ObjC block ISA**: Capture uses `_NSConcreteMallocBlock` (heap block),
   not `_NSConcreteGlobalBlock`. Global blocks cannot capture variables.

## Requirements
- Developer ID codesigning — unsigned binary returns `displayID = 0`
- macOS 10.15+ (Catalina or later)
- Not allowed in Mac App Store
- May break on future macOS updates

## Signing
```bash
codesign --sign "Developer ID Application: Your Name (TEAMID)" \
  --entitlements entitlements.plist \
  dist/macos/SideScreen
```

## Runtime behaviour on unsigned binary
`create_virtual()` returns `Err(DisplayError::VirtualDisplayFailed(...))` with
a message explaining the signing requirement. No fake success is reported.
