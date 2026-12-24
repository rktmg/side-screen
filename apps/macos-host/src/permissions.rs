//! The two macOS privacy permissions SideScreen needs.

use crate::cf::{self, optional_symbol, CFTypeRef};

#[cfg_attr(target_vendor = "apple", link(name = "ApplicationServices", kind = "framework"))]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> u8;
    static kAXTrustedCheckOptionPrompt: CFTypeRef;
}

type AccessFn = unsafe extern "C" fn() -> bool;

/// Screen Recording. Before macOS 10.15 no permission exists.
pub fn can_capture() -> bool {
    unsafe { optional_symbol::<AccessFn>(c"CGPreflightScreenCaptureAccess").is_none_or(|f| f()) }
}

/// Shows the system prompt the first time and adds the app to the list.
pub fn request_capture() {
    if let Some(f) = unsafe { optional_symbol::<AccessFn>(c"CGRequestScreenCaptureAccess") } {
        unsafe { f() };
    }
}

/// Accessibility, needed to move the mouse and type.
pub fn can_control() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

pub fn request_control() {
    let options = cf::dictionary(&[(unsafe { kAXTrustedCheckOptionPrompt }, cf::boolean(true))]);
    unsafe { AXIsProcessTrustedWithOptions(options.get()) };
}
