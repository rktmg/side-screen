//! Just enough of the Objective-C runtime to use AppKit from Rust.

use std::ffi::{c_char, c_void, CStr, CString};

pub type Id = *mut c_void;
pub type Sel = *mut c_void;

#[cfg_attr(target_vendor = "apple", link(name = "objc"))]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    pub fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn class_addMethod(class: Id, sel: Sel, imp: *const c_void, types: *const c_char) -> i8;
    pub fn objc_msgSend();
}
#[cfg_attr(target_vendor = "apple", link(name = "AppKit", kind = "framework"))]
extern "C" {}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// `msg![receiver, "selector:", value => Type; ReturnType]`
///
/// `objc_msgSend` must always be called through the method's exact C type, so
/// every argument states its type. Do not use it for methods that return
/// structs: those need a different entry point on Intel.
macro_rules! msg {
    ($obj:expr, $sel:literal $(, $arg:expr => $ty:ty)*; $ret:ty) => {{
        const NAME: &std::ffi::CStr = match std::ffi::CStr::from_bytes_with_nul(concat!($sel, "\0").as_bytes()) {
            Ok(s) => s,
            Err(_) => panic!("bad selector"),
        };
        let send: unsafe extern "C" fn($crate::objc::Id, $crate::objc::Sel $(, $ty)*) -> $ret =
            std::mem::transmute($crate::objc::objc_msgSend as unsafe extern "C" fn());
        send($obj, $crate::objc::sel_registerName(NAME.as_ptr()) $(, $arg)*)
    }};
}
pub(crate) use msg;

pub fn class(name: &CStr) -> Id {
    let c = unsafe { objc_getClass(name.as_ptr()) };
    assert!(!c.is_null(), "missing Objective-C class {name:?}");
    c
}

/// Autoreleased NSString.
pub fn string(s: &str) -> Id {
    let c = CString::new(s.replace('\0', "")).unwrap_or_default();
    unsafe { msg![class(c"NSString"), "stringWithUTF8String:", c.as_ptr() => *const c_char; Id] }
}

/// Define an NSObject subclass with `-(ret)sel:(id)arg` methods and return a
/// new instance. `types` is the Objective-C type encoding.
pub fn object_with_methods(name: &CStr, methods: &[(&CStr, *const c_void, &CStr)]) -> Id {
    unsafe {
        let c = objc_allocateClassPair(class(c"NSObject"), name.as_ptr(), 0);
        assert!(!c.is_null(), "class {name:?} already exists");
        for (sel, imp, types) in methods {
            class_addMethod(c, sel_registerName(sel.as_ptr()), *imp, types.as_ptr());
        }
        objc_registerClassPair(c);
        msg![c, "new"; Id]
    }
}
